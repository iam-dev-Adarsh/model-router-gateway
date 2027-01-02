use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router as AxumRouter};
use model_router_gateway::auth::{ApiKey, RuntimeAuth};
use model_router_gateway::config::Config;
use model_router_gateway::decision::RoutingDecision;
use model_router_gateway::mock::{build_mock_app, MockBackend, MockOptions};
use model_router_gateway::server::{build_app, AppState};
use reqwest::{Client, Response};
use serde_json::{json, Value};
use tokio::net::TcpListener;

const DEV_KEY: &str = "dev-key-123";
const BATCH_KEY: &str = "batch-key-123";
const ADMIN_PASSWORD: &str = "admin-secret-123";

fn fast_config() -> String {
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

fn point_at(addresses: &[String; 3], text: String) -> String {
    text.replace("http://127.0.0.1:9001", &format!("http://{}", addresses[0]))
        .replace("http://127.0.0.1:9002", &format!("http://{}", addresses[1]))
        .replace("http://127.0.0.1:9003", &format!("http://{}", addresses[2]))
}

async fn spawn_mock(name: &str) -> (String, Arc<MockBackend>) {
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
    (format!("http://{addr}"), backend)
}

struct TestStack {
    gateway: String,
    state: Arc<AppState>,
    client: Client,
    mocks: Vec<(String, Arc<MockBackend>, String)>,
    config_path: std::path::PathBuf,
}

impl TestStack {
    async fn start(config_text: String, admin_password: Option<&str>) -> TestStack {
        let mut addresses = Vec::new();
        let mut mocks = Vec::new();
        for name in ["mock-a", "mock-b", "mock-c"] {
            let (url, backend) = spawn_mock(name).await;
            addresses.push(url.trim_start_matches("http://").to_string());
            mocks.push((name.to_string(), backend, url));
        }
        let text = point_at(
            &[
                addresses[0].clone(),
                addresses[1].clone(),
                addresses[2].clone(),
            ],
            config_text,
        );
        let config = Config::parse(&text).expect("test config must be valid");
        let unique = format!(
            "router-day4-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let config_path = std::env::temp_dir().join(unique);
        std::fs::write(&config_path, &text).expect("write temp config");
        let auth = RuntimeAuth {
            api_keys: vec![
                ApiKey {
                    key: DEV_KEY.to_string(),
                    name: "dev".to_string(),
                },
                ApiKey {
                    key: BATCH_KEY.to_string(),
                    name: "batch".to_string(),
                },
            ],
            admin_password: admin_password.map(str::to_string),
            backend_keys: Default::default(),
        };
        let state =
            AppState::new_with_config_path(config, auth, config_path.clone()).expect("state");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind gateway");
        let gateway_addr = listener.local_addr().expect("gateway addr");
        let app_state = state.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                build_app(app_state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .expect("gateway server");
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client");
        let stack = TestStack {
            gateway: format!("http://{gateway_addr}"),
            state,
            client,
            mocks,
            config_path,
        };
        stack
            .wait_until("initial health checks", |s| {
                s.state
                    .runtime()
                    .router
                    .registry()
                    .snapshots(std::time::Instant::now())
                    .iter()
                    .all(|b| b.last_check_ok == Some(true))
            })
            .await;
        stack
    }

    fn rewrite_config(&self, text: &str) -> String {
        let addresses = [
            self.mocks[0].2.trim_start_matches("http://").to_string(),
            self.mocks[1].2.trim_start_matches("http://").to_string(),
            self.mocks[2].2.trim_start_matches("http://").to_string(),
        ];
        point_at(&addresses, text.to_string())
    }

    fn write_config_file(&self, text: &str) {
        std::fs::write(&self.config_path, text).expect("write config");
    }

    async fn chat(&self, key: &str, content: &str) -> Response {
        self.client
            .post(format!("{}/v1/chat/completions", self.gateway))
            .bearer_auth(key)
            .json(&json!({
                "model": "chat-default",
                "stream": false,
                "messages": [{"role": "user", "content": content}]
            }))
            .send()
            .await
            .expect("chat request")
    }

    fn last_decision(&self) -> RoutingDecision {
        self.state
            .decisions
            .recent()
            .last()
            .cloned()
            .expect("a decision must be recorded")
    }

    async fn login_cookie(&self, password: &str) -> Response {
        self.client
            .post(format!("{}/admin/api/login", self.gateway))
            .json(&json!({"user": "admin", "password": password}))
            .send()
            .await
            .expect("login request")
    }

    fn cookie_from(response: &Response) -> String {
        response
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .expect("set-cookie header")
            .to_string()
    }

    async fn wait_until<F: Fn(&TestStack) -> bool>(&self, what: &str, check: F) {
        for _ in 0..300 {
            if check(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for: {what}");
    }
}

impl Drop for TestStack {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.config_path);
    }
}

fn content_of(body: &Value) -> &str {
    body["choices"][0]["message"]["content"]
        .as_str()
        .expect("content")
}

#[tokio::test]
async fn reload_with_new_backend_is_used_by_next_request() {
    let stack = TestStack::start(fast_config(), Some(ADMIN_PASSWORD)).await;
    let response = stack.chat(DEV_KEY, "before reload").await;
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    assert!(content_of(&body).starts_with("mock-a:"), "{body}");
    assert_eq!(stack.state.runtime().generation, 1);

    // New config adds backend mock-d on its own server and sends chat to it only.
    let (mock_d_url, _mock_d) = spawn_mock("mock-d").await;
    let mut text = fast_config()
        .replace(
            "[[aliases]]",
            &format!(
                "[[backends]]\nname = \"mock-d\"\nurl = \"{mock_d_url}\"\nweight = 1\ncost_per_1k_tokens = 0.40\nhealth_path = \"/health\"\nhealth_interval_ms = 60000\nhealth_timeout_ms = 1000\nmax_failures = 3\nopen_ms = 5000\n\n[[aliases]]"
            ),
        )
        .replace(
            "backends = [\"mock-a\", \"mock-b\", \"mock-c\"]",
            "backends = [\"mock-a\", \"mock-b\", \"mock-c\", \"mock-d\"]",
        )
        .replace(
            "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
            "weights = { \"mock-d\" = 1 }",
        );
    // Keep the long_context and tool_use routes valid: they still name mock-a and mock-b.
    text = stack.rewrite_config(&text);
    stack.write_config_file(&text);

    let generation = stack.state.reload().expect("valid reload must apply");
    assert_eq!(generation, 2);
    assert_eq!(stack.state.runtime().generation, 2);

    let response = stack.chat(DEV_KEY, "after reload").await;
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    assert!(
        content_of(&body).starts_with("mock-d:"),
        "next request must use the new backend: {body}"
    );
    let decision = stack.last_decision();
    assert_eq!(decision.backend.as_deref(), Some("mock-d"));
    assert_eq!(
        decision.reason,
        "route=chat, request_type=chat, picked mock-d by weighted round robin (weights: mock-d=1)"
    );

    // Admin status reports the new generation and backends.
    let login = stack.login_cookie(ADMIN_PASSWORD).await;
    assert_eq!(login.status().as_u16(), 200);
    let cookie = TestStack::cookie_from(&login);
    let status: Value = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .header("Cookie", cookie)
        .send()
        .await
        .expect("status")
        .json()
        .await
        .expect("json");
    assert_eq!(status["config_generation"], 2);
    let names: Vec<&str> = status["backends"]
        .as_array()
        .expect("backends")
        .iter()
        .map(|b| b["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["mock-a", "mock-b", "mock-c", "mock-d"]);
}

#[tokio::test]
async fn reload_with_broken_file_is_rejected_and_old_config_still_serves() {
    let stack = TestStack::start(fast_config(), Some(ADMIN_PASSWORD)).await;
    let response = stack.chat(DEV_KEY, "before bad reload").await;
    assert_eq!(response.status().as_u16(), 200);

    // Semantically invalid: port 0 is outside the allowed range.
    let broken = stack.rewrite_config(&fast_config().replace("port = 8080", "port = 0"));
    stack.write_config_file(&broken);
    let err = stack
        .state
        .reload()
        .expect_err("broken config must be rejected");
    assert!(err.contains("server.port"), "{err}");
    assert!(err.contains("1 and 65535"), "{err}");
    assert_eq!(
        stack.state.runtime().generation,
        1,
        "generation must not change"
    );

    // Syntax error is rejected too.
    stack.write_config_file("this is not = valid toml [[[");
    let err = stack.state.reload().expect_err("bad toml must be rejected");
    assert!(err.contains("config error"), "{err}");
    assert_eq!(stack.state.runtime().generation, 1);

    // The old config still serves requests from all three mock backends.
    for _ in 0..4 {
        let response = stack.chat(DEV_KEY, "after bad reload").await;
        assert_eq!(response.status().as_u16(), 200);
        let body: Value = response.json().await.expect("json");
        let content = content_of(&body);
        assert!(
            content.starts_with("mock-a:") || content.starts_with("mock-b:"),
            "{content}"
        );
    }

    // A good file after a bad one still applies.
    stack.write_config_file(&stack.rewrite_config(&fast_config()));
    let generation = stack.state.reload().expect("valid reload after bad one");
    assert_eq!(generation, 2);
}

#[tokio::test]
async fn in_flight_request_keeps_config_it_started_with() {
    let text = fast_config().replace(
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
        "weights = { \"mock-a\" = 1 }",
    );
    let stack = TestStack::start(text, Some(ADMIN_PASSWORD)).await;
    // Slow mock-a so the first request is still running when the reload happens.
    let control = stack
        .client
        .post(format!("{}/control", stack.mocks[0].2))
        .json(&json!({"latency_ms": 500}))
        .send()
        .await
        .expect("control");
    assert_eq!(control.status().as_u16(), 200);

    let client = stack.client.clone();
    let url = format!("{}/v1/chat/completions", stack.gateway);
    let in_flight = tokio::spawn(async move {
        client
            .post(&url)
            .bearer_auth(DEV_KEY)
            .json(&json!({
                "model": "chat-default",
                "stream": false,
                "messages": [{"role": "user", "content": "slow request"}]
            }))
            .send()
            .await
            .expect("chat")
            .json::<Value>()
            .await
            .expect("json")
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Reload: chat now goes to mock-b only.
    let new_text = stack.rewrite_config(&fast_config().replace(
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
        "weights = { \"mock-b\" = 1 }",
    ));
    stack.write_config_file(&new_text);
    let generation = stack.state.reload().expect("reload");
    assert_eq!(generation, 2);

    // The in-flight request still finishes on mock-a, the old config.
    let body = in_flight.await.expect("in-flight task");
    assert!(content_of(&body).starts_with("mock-a:"), "{body}");
    let decisions = stack.state.decisions.recent();
    let slow = decisions
        .iter()
        .find(|d| d.attempts.iter().any(|a| a.latency_ms >= 400))
        .expect("slow decision");
    assert_eq!(slow.backend.as_deref(), Some("mock-a"));

    // The next request uses the new config and goes to mock-b.
    let response = stack.chat(DEV_KEY, "after reload").await;
    let body: Value = response.json().await.expect("json");
    assert!(content_of(&body).starts_with("mock-b:"), "{body}");
    assert_eq!(stack.last_decision().backend.as_deref(), Some("mock-b"));
}

#[tokio::test]
async fn admin_is_refused_with_reason_when_admin_password_env_is_missing() {
    let stack = TestStack::start(fast_config(), None).await;

    let page = stack
        .client
        .get(format!("{}/admin", stack.gateway))
        .send()
        .await
        .expect("admin page");
    assert_eq!(page.status().as_u16(), 503);
    let text = page.text().await.expect("text");
    assert!(text.contains("admin is disabled"), "{text}");
    assert!(text.contains("ROUTER_ADMIN_PASSWORD"), "{text}");
    assert!(text.contains("not set"), "{text}");

    let status = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .send()
        .await
        .expect("admin status");
    assert_eq!(status.status().as_u16(), 503);
    assert!(status
        .text()
        .await
        .expect("text")
        .contains("ROUTER_ADMIN_PASSWORD"));

    let login = stack.login_cookie(ADMIN_PASSWORD).await;
    assert_eq!(login.status().as_u16(), 503);
    assert!(login
        .text()
        .await
        .expect("text")
        .contains("admin is disabled"));

    // The data plane still works.
    let response = stack.chat(DEV_KEY, "still serving").await;
    assert_eq!(response.status().as_u16(), 200);
    let metrics = stack
        .client
        .get(format!("{}/metrics", stack.gateway))
        .send()
        .await
        .expect("metrics");
    assert_eq!(metrics.status().as_u16(), 200);
}

#[tokio::test]
async fn admin_login_sets_signed_http_only_cookie_and_logout_clears_it() {
    let stack = TestStack::start(fast_config(), Some(ADMIN_PASSWORD)).await;

    let page = stack
        .client
        .get(format!("{}/admin", stack.gateway))
        .send()
        .await
        .expect("admin page");
    assert_eq!(page.status().as_u16(), 200);

    let status = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .send()
        .await
        .expect("status");
    assert_eq!(status.status().as_u16(), 401);

    // Wrong user or password is refused and sets no cookie.
    let wrong = stack.login_cookie("wrong-password").await;
    assert_eq!(wrong.status().as_u16(), 401);
    assert!(wrong.headers().get("set-cookie").is_none());
    let wrong_user = stack
        .client
        .post(format!("{}/admin/api/login", stack.gateway))
        .json(&json!({"user": "root", "password": ADMIN_PASSWORD}))
        .send()
        .await
        .expect("login");
    assert_eq!(wrong_user.status().as_u16(), 401);

    // Good login: signed cookie, HttpOnly, with expiry.
    let login = stack.login_cookie(ADMIN_PASSWORD).await;
    assert_eq!(login.status().as_u16(), 200);
    let set_cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("set-cookie")
        .to_string();
    assert!(set_cookie.starts_with("router_admin=v1."), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");
    assert!(set_cookie.contains("Path=/admin"), "{set_cookie}");
    assert!(set_cookie.contains("Max-Age=28800"), "{set_cookie}");
    let cookie = TestStack::cookie_from(&login);

    let ok = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .header("Cookie", cookie.clone())
        .send()
        .await
        .expect("status");
    assert_eq!(ok.status().as_u16(), 200);

    // A tampered cookie is rejected.
    let tampered = format!("{cookie}x");
    let bad = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .header("Cookie", tampered)
        .send()
        .await
        .expect("status");
    assert_eq!(bad.status().as_u16(), 401);

    // Logout clears the cookie.
    let logout = stack
        .client
        .post(format!("{}/admin/api/logout", stack.gateway))
        .header("Cookie", cookie)
        .send()
        .await
        .expect("logout");
    assert_eq!(logout.status().as_u16(), 200);
    let cleared = logout
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("clearing set-cookie")
        .to_string();
    assert!(cleared.starts_with("router_admin=;"), "{cleared}");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(cleared.contains("HttpOnly"), "{cleared}");
}

#[tokio::test]
async fn login_rate_limit_returns_429_after_five_tries() {
    let stack = TestStack::start(fast_config(), Some(ADMIN_PASSWORD)).await;

    for i in 1..=5 {
        let response = stack.login_cookie("wrong-password").await;
        assert_eq!(response.status().as_u16(), 401, "try {i}");
    }
    let sixth = stack.login_cookie("wrong-password").await;
    assert_eq!(sixth.status().as_u16(), 429);
    let retry_after = sixth
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .expect("Retry-After header");
    assert!(
        (1..=60).contains(&retry_after),
        "Retry-After was {retry_after}"
    );
    assert!(sixth.headers().get("set-cookie").is_none());
    let body: Value = sixth.json().await.expect("json");
    assert_eq!(body["error"]["code"], "too_many_attempts");
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert_eq!(body["error"]["retry_after"], retry_after);

    // Even the right password is refused while the IP is over the limit.
    let good = stack.login_cookie(ADMIN_PASSWORD).await;
    assert_eq!(good.status().as_u16(), 429);
}

#[tokio::test]
async fn backend_api_key_from_env_is_sent_to_the_backend() {
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let app = AxumRouter::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .route(
            "/v1/chat/completions",
            post(
                |State(captured): State<Arc<Mutex<Vec<String>>>>, headers: HeaderMap| async move {
                    let value = headers
                        .get(AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("none")
                        .to_string();
                    captured.lock().unwrap().push(value);
                    Json(json!({
                        "id": "echo",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "secure-a",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "echo ok"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
                    }))
                },
            ),
        )
        .with_state(captured.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("echo server");
    });

    // Unique backend name so the env var name cannot clash with other tests.
    let text = fast_config()
        .replace("mock-a", "secure-a")
        .replace("http://127.0.0.1:9001", &format!("http://{addr}"));
    std::env::set_var("ROUTER_KEY_SECURE_A", "backend-secret-123");
    let stack = TestStack::start(text, Some(ADMIN_PASSWORD)).await;
    let response = stack.chat(DEV_KEY, "hello secure").await;
    assert_eq!(response.status().as_u16(), 200);
    let decision = stack.last_decision();
    assert_eq!(decision.backend.as_deref(), Some("secure-a"));
    let seen = captured.lock().unwrap().clone();
    assert_eq!(seen, vec!["Bearer backend-secret-123".to_string()]);
}

#[tokio::test]
async fn request_id_is_echoed_in_response_header_and_decision() {
    let stack = TestStack::start(fast_config(), Some(ADMIN_PASSWORD)).await;

    // Echo the client id when it is supplied.
    let response = stack
        .client
        .post(format!("{}/v1/chat/completions", stack.gateway))
        .bearer_auth(DEV_KEY)
        .header("X-Request-Id", "client-req-42")
        .json(&json!({
            "model": "chat-default",
            "messages": [{"role": "user", "content": "with id"}]
        }))
        .send()
        .await
        .expect("chat");
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some("client-req-42")
    );
    let decision = stack.last_decision();
    assert_eq!(decision.request_id, "client-req-42");
    assert!(decision
        .log_line()
        .contains("\"request_id\":\"client-req-42\""));

    // Generate one when the client sends none, and echo it too.
    let response = stack.chat(DEV_KEY, "without id").await;
    assert_eq!(response.status().as_u16(), 200);
    let echoed = response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .expect("x-request-id")
        .to_string();
    assert!(echoed.starts_with("req-"), "{echoed}");
    assert_eq!(stack.last_decision().request_id, echoed);
}
