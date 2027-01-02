//! Runs the real gateway binary with in-process mock backends and reads the
//! structured JSON log lines from its stdout.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use model_router_gateway::mock::{build_mock_app, MockBackend, MockOptions};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;

const API_KEY: &str = "test-key-123";

fn base_config() -> String {
    include_str!("../config/router.toml")
        .to_string()
        .replace("health_interval_ms = 2000", "health_interval_ms = 60000")
        .replace("max_failures = 3", "max_failures = 2")
        .replace("open_ms = 5000", "open_ms = 300")
        .replace("backend_timeout_ms = 30000", "backend_timeout_ms = 1000")
        .replace("connect_timeout_ms = 2000", "connect_timeout_ms = 500")
        .replace("base_backoff_ms = 100", "base_backoff_ms = 5")
        .replace("max_backoff_ms = 1000", "max_backoff_ms = 10")
}

struct Gateway {
    child: Child,
    url: String,
    logs: Arc<Mutex<Vec<Value>>>,
    config_path: std::path::PathBuf,
    client: Client,
    mocks: Vec<(String, Arc<MockBackend>, String)>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.config_path);
    }
}

impl Gateway {
    async fn start() -> Gateway {
        let mut addresses = Vec::new();
        let mut mocks = Vec::new();
        for name in ["mock-a", "mock-b", "mock-c"] {
            let backend = MockBackend::new(MockOptions {
                name: name.to_string(),
                chunk_ms: 0,
                words_per_reply: 8,
                ..MockOptions::default()
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
            let addr = listener.local_addr().expect("mock addr");
            let app_backend = backend.clone();
            tokio::spawn(async move {
                axum::serve(listener, build_mock_app(app_backend))
                    .await
                    .expect("mock server");
            });
            addresses.push(addr.to_string());
            mocks.push((name.to_string(), backend, format!("http://{addr}")));
        }
        // Pick a free port for the gateway, then release it for the child process.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind port probe");
        let port = probe.local_addr().expect("probe addr").port();
        drop(probe);

        let text = base_config()
            .replace("port = 8080", &format!("port = {port}"))
            .replace("http://127.0.0.1:9001", &format!("http://{}", addresses[0]))
            .replace("http://127.0.0.1:9002", &format!("http://{}", addresses[1]))
            .replace("http://127.0.0.1:9003", &format!("http://{}", addresses[2]));
        let unique = format!(
            "router-day4-logs-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let config_path = std::env::temp_dir().join(unique);
        std::fs::write(&config_path, &text).expect("write config");

        let mut child = Command::new(env!("CARGO_BIN_EXE_gateway"))
            .arg("--config")
            .arg(&config_path)
            .env("ROUTER_API_KEYS", format!("{API_KEY}:dev"))
            .env("ROUTER_ADMIN_PASSWORD", "admin-secret-123")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn gateway binary");
        let stdout = child.stdout.take().expect("stdout pipe");
        let logs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = logs.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    sink.lock().unwrap().push(value);
                }
            }
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client");
        let url = format!("http://127.0.0.1:{port}");
        let gateway = Gateway {
            child,
            url,
            logs,
            config_path,
            client,
            mocks,
        };
        for _ in 0..200 {
            if gateway
                .client
                .get(format!("{}/healthz", gateway.url))
                .send()
                .await
                .is_ok()
            {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("gateway binary did not start on port {port}");
    }

    async fn chat(&self, content: &str, request_id: Option<&str>) -> reqwest::Response {
        let mut request = self
            .client
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(API_KEY)
            .json(&json!({
                "model": "chat-default",
                "stream": false,
                "messages": [{"role": "user", "content": content}]
            }));
        if let Some(id) = request_id {
            request = request.header("X-Request-Id", id);
        }
        request.send().await.expect("chat")
    }

    async fn control(&self, index: usize, patch: Value) {
        let response = self
            .client
            .post(format!("{}/control", self.mocks[index].2))
            .json(&patch)
            .send()
            .await
            .expect("control");
        assert_eq!(response.status().as_u16(), 200);
    }

    fn reload_config_file(&self) {
        let pid = self.child.id().to_string();
        let status = Command::new("kill")
            .args(["-HUP", &pid])
            .status()
            .expect("send SIGHUP");
        assert!(status.success(), "kill -HUP failed");
    }

    fn lines(&self) -> Vec<Value> {
        self.logs.lock().unwrap().clone()
    }

    async fn wait_for_log<F: Fn(&Value) -> bool>(&self, what: &str, check: F) -> Value {
        for _ in 0..300 {
            if let Some(line) = self.lines().into_iter().find(|line| check(line)) {
                return line;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for log line: {what}");
    }
}

#[tokio::test]
async fn structured_request_log_has_all_fields_and_request_id() {
    let gateway = Gateway::start().await;

    let response = gateway.chat("hello router", Some("log-req-1")).await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some("log-req-1")
    );

    let line = gateway
        .wait_for_log("request log line", |line| {
            line["event"] == "request" && line["request_id"] == "log-req-1"
        })
        .await;
    assert!(line["ts_ms"].as_u64().expect("ts_ms") > 1_600_000_000_000);
    assert_eq!(line["key"], "dev");
    assert_eq!(line["route"], "chat-default");
    assert_eq!(line["backend"], "mock-a");
    assert_eq!(line["status"], 200);
    assert_eq!(line["tokens"], 12);
    assert_eq!(line["prompt_tokens"], 4);
    assert_eq!(line["completion_tokens"], 8);
    assert_eq!(line["retries"], 0);
    assert_eq!(line["fallbacks_tried"], json!([]));
    assert!(line["latency_ms"].as_u64().is_some());
    assert!(line["cost_usd"].as_f64().unwrap() > 0.0);
    let attempts = line["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["backend"], "mock-a");
    assert_eq!(attempts[0]["outcome"], "success");
    let reason = line["reason"].as_str().expect("reason");
    assert!(
        reason.starts_with("route=chat, request_type=chat, picked mock-a"),
        "{reason}"
    );

    // Fail mock-a and send requests until one falls back to mock-b.
    gateway.control(0, json!({"error_rate": 1.0})).await;
    let mut fallback_line = None;
    for i in 0..6 {
        let response = gateway.chat(&format!("fallback {i}"), None).await;
        assert_eq!(response.status().as_u16(), 200);
        let echoed = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .expect("generated x-request-id")
            .to_string();
        assert!(echoed.starts_with("req-"), "{echoed}");
        let line = gateway
            .wait_for_log("request line for generated id", |line| {
                line["event"] == "request" && line["request_id"] == echoed.as_str()
            })
            .await;
        if line["retries"] == 1 {
            fallback_line = Some(line);
            break;
        }
    }
    let line = fallback_line.expect("one request must fall back after mock-a fails");
    assert_eq!(line["backend"], "mock-b");
    assert_eq!(line["retries"], 1);
    assert_eq!(line["fallbacks_tried"], json!(["mock-a"]));
    let attempts = line["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["backend"], "mock-a");
    assert_eq!(attempts[0]["outcome"], "failed");
    assert_eq!(attempts[1]["backend"], "mock-b");
    assert_eq!(attempts[1]["outcome"], "success");
    assert_eq!(line["status"], 200);
}

#[tokio::test]
async fn sighup_logs_config_reload_and_breaker_changes() {
    let gateway = Gateway::start().await;
    let original = std::fs::read_to_string(&gateway.config_path).expect("read config");

    // Broken config: one rejected reload line, gateway stays up, old config serves.
    std::fs::write(
        &gateway.config_path,
        original.replace("port = ", "port = 0\n# was "),
    )
    .expect("write broken config");
    gateway.reload_config_file();
    let rejected = gateway
        .wait_for_log("rejected reload line", |line| {
            line["event"] == "config_reload" && line["result"] == "rejected"
        })
        .await;
    assert_eq!(rejected["generation"], 1);
    assert!(
        rejected["reason"]
            .as_str()
            .expect("reason")
            .contains("server.port"),
        "{rejected}"
    );
    let response = gateway.chat("still serving", None).await;
    assert_eq!(response.status().as_u16(), 200);

    // Good config: one applied reload line with generation 2.
    std::fs::write(&gateway.config_path, &original).expect("restore config");
    gateway.reload_config_file();
    let applied = gateway
        .wait_for_log("applied reload line", |line| {
            line["event"] == "config_reload" && line["result"] == "applied"
        })
        .await;
    assert_eq!(applied["generation"], 2);
    assert_eq!(applied["backends"], 3);
    assert_eq!(applied["routes"], 3);
    let reload_lines: Vec<Value> = gateway
        .lines()
        .into_iter()
        .filter(|line| line["event"] == "config_reload")
        .collect();
    assert_eq!(
        reload_lines.len(),
        2,
        "one line per reload: {reload_lines:?}"
    );

    // Breaker change lines: fail mock-a until the breaker opens, then let the
    // open wait pass and see the move to half-open.
    gateway.control(0, json!({"error_rate": 1.0})).await;
    for i in 0..6 {
        let response = gateway.chat(&format!("breaker {i}"), None).await;
        assert_eq!(response.status().as_u16(), 200);
        let has_open = gateway.lines().iter().any(|line| {
            line["event"] == "breaker_change"
                && line["backend"] == "mock-a"
                && line["from"] == "closed"
                && line["to"] == "open"
        });
        if has_open {
            break;
        }
    }
    let opened = gateway
        .wait_for_log("breaker open line", |line| {
            line["event"] == "breaker_change"
                && line["backend"] == "mock-a"
                && line["from"] == "closed"
                && line["to"] == "open"
        })
        .await;
    assert_eq!(opened["reason"], "request failures reached max_failures");
    assert_eq!(opened["breaker_opens"], 1);
    assert!(opened["ts_ms"].as_u64().is_some());

    tokio::time::sleep(Duration::from_millis(400)).await;
    let response = gateway.chat("after open wait", None).await;
    assert_eq!(response.status().as_u16(), 200);
    let half_open = gateway
        .wait_for_log("breaker half-open line", |line| {
            line["event"] == "breaker_change"
                && line["backend"] == "mock-a"
                && line["from"] == "open"
                && line["to"] == "half-open"
        })
        .await;
    assert_eq!(half_open["reason"], "open wait elapsed");
}
