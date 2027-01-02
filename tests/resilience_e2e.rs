use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use model_router_gateway::auth::{ApiKey, RuntimeAuth};
use model_router_gateway::config::Config;
use model_router_gateway::decision::RoutingDecision;
use model_router_gateway::mock::{build_mock_app, MockBackend, MockOptions};
use model_router_gateway::resilience::BackendSnapshot;
use model_router_gateway::server::{build_app, AppState};
use reqwest::{Client, Response};
use serde_json::{json, Value};
use tokio::net::TcpListener;

const DEV_KEY: &str = "dev-key-123";
const BATCH_KEY: &str = "batch-key-123";
const ADMIN_PASSWORD: &str = "admin-secret-123";

fn sample_raw() -> String {
    include_str!("../config/router.toml").to_string()
}

/// Quiet background health checks and fast failure detection for tests.
fn fast_config() -> String {
    sample_raw()
        .replace("health_interval_ms = 2000", "health_interval_ms = 60000")
        .replace("max_failures = 3", "max_failures = 2")
        .replace("open_ms = 5000", "open_ms = 300")
        .replace("backend_timeout_ms = 30000", "backend_timeout_ms = 1000")
        .replace("connect_timeout_ms = 2000", "connect_timeout_ms = 500")
        .replace("base_backoff_ms = 100", "base_backoff_ms = 5")
        .replace("max_backoff_ms = 1000", "max_backoff_ms = 10")
}

struct TestStack {
    gateway: String,
    state: Arc<AppState>,
    client: Client,
    mocks: Vec<(String, Arc<MockBackend>, String)>,
}

impl TestStack {
    async fn start(config_text: String) -> TestStack {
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
            addresses.push(addr);
            mocks.push((name.to_string(), backend, format!("http://{addr}")));
        }
        let text = config_text
            .replace("http://127.0.0.1:9001", &format!("http://{}", addresses[0]))
            .replace("http://127.0.0.1:9002", &format!("http://{}", addresses[1]))
            .replace("http://127.0.0.1:9003", &format!("http://{}", addresses[2]));
        let config = Config::parse(&text).expect("test config must be valid");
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
            admin_password: Some(ADMIN_PASSWORD.to_string()),
            backend_keys: Default::default(),
        };
        let state = AppState::new(config, auth).expect("state");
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
        TestStack {
            gateway: format!("http://{gateway_addr}"),
            state,
            client,
            mocks,
        }
    }

    async fn control(&self, mock_index: usize, patch: Value) {
        let base = &self.mocks[mock_index].2;
        let response = self
            .client
            .post(format!("{base}/control"))
            .json(&patch)
            .send()
            .await
            .expect("control request");
        assert_eq!(response.status().as_u16(), 200, "control patch failed");
    }

    async fn recover(&self, mock_index: usize) {
        let base = &self.mocks[mock_index].2;
        let response = self
            .client
            .post(format!("{base}/control/recover"))
            .send()
            .await
            .expect("recover request");
        assert_eq!(response.status().as_u16(), 200, "recover failed");
    }

    fn snapshot(&self, name: &str) -> BackendSnapshot {
        self.state
            .runtime()
            .router
            .registry()
            .get(name)
            .expect("backend")
            .snapshot(Instant::now())
    }

    fn mock_requests(&self, mock_index: usize) -> u64 {
        self.mocks[mock_index].1.snapshot().requests
    }

    async fn chat(&self, key: &str, stream: bool, content: &str) -> Response {
        self.client
            .post(format!("{}/v1/chat/completions", self.gateway))
            .bearer_auth(key)
            .json(&json!({
                "model": "chat-default",
                "stream": stream,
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

    async fn wait_until<F: Fn(&TestStack) -> bool>(&self, what: &str, check: F) {
        for _ in 0..300 {
            if check(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    async fn wait_initial_health(&self) {
        self.wait_until("initial health checks", |s| {
            s.state
                .runtime()
                .router
                .registry()
                .snapshots(Instant::now())
                .iter()
                .all(|b| b.last_check_ok == Some(true))
        })
        .await;
    }
}

fn spawn_request(
    client: &Client,
    gateway: &str,
    key: &str,
) -> tokio::task::JoinHandle<(u16, Value)> {
    let client = client.clone();
    let url = format!("{gateway}/v1/chat/completions");
    let key = key.to_string();
    tokio::spawn(async move {
        let response = client
            .post(&url)
            .bearer_auth(key)
            .json(&json!({
                "model": "chat-default",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .expect("chat request");
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        (status, body)
    })
}

#[tokio::test]
async fn health_check_marks_backend_unhealthy_and_skips_it() {
    let text = sample_raw()
        .replace("health_interval_ms = 2000", "health_interval_ms = 100")
        .replace("health_timeout_ms = 1000", "health_timeout_ms = 100")
        .replace("open_ms = 5000", "open_ms = 400");
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;

    let initial = stack.snapshot("mock-a");
    assert_eq!(initial.state, "closed");
    assert_eq!(initial.failures, 0);
    assert_eq!(initial.health_failures, 0);
    assert!(initial.last_check_ms.is_some());
    assert!(initial.last_check_latency_ms.is_some());

    // Hang mock-a: /health returns 503 and chat requests would hang.
    stack.control(0, json!({"hang": true})).await;
    stack
        .wait_until("mock-a breaker open", |s| {
            s.snapshot("mock-a").state == "open"
        })
        .await;
    let open = stack.snapshot("mock-a");
    assert_eq!(open.last_check_ok, Some(false));
    assert!(open.health_failures >= 1);
    assert!(open.breaker_opens >= 1);

    // Traffic moves to the other backends and mock-a is skipped with the health reason.
    let response = stack.chat(DEV_KEY, false, "hello").await;
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    let content = body["choices"][0]["message"]["content"]
        .as_str()
        .expect("content");
    assert!(
        content.starts_with("mock-b:") || content.starts_with("mock-c:"),
        "{content}"
    );
    let decision = stack.last_decision();
    assert_ne!(decision.backend.as_deref(), Some("mock-a"));
    assert!(
        decision
            .skipped
            .iter()
            .any(|s| s.backend == "mock-a" && s.reason == "health check failed"),
        "{:?}",
        decision.skipped
    );
    assert_eq!(decision.attempts.len(), 1);
    assert!(!decision.attempts[0].probe);

    // Recover mock-a. After the open wait, a healthy check closes the breaker.
    stack.recover(0).await;
    stack
        .wait_until("mock-a closed", |s| s.snapshot("mock-a").state == "closed")
        .await;
    let closed = stack.snapshot("mock-a");
    assert_eq!(closed.last_check_ok, Some(true));
    assert_eq!(closed.health_failures, 0);
    assert_eq!(closed.failures, 0);
}

#[tokio::test]
async fn passive_failures_open_breaker_then_probe_fail_and_close() {
    let text = fast_config()
        .replace("max_attempts = 2", "max_attempts = 1")
        .replace(
            "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
            "weights = { \"mock-a\" = 1 }",
        );
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"error_rate": 1.0})).await;

    // Request 1: mock-a fails, breaker stays closed with one failure.
    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 502);
    let snapshot = stack.snapshot("mock-a");
    assert_eq!(snapshot.state, "closed");
    assert_eq!(snapshot.failures, 1);
    assert_eq!(snapshot.breaker_opens, 0);

    // Request 2: second failure reaches max_failures and opens the breaker.
    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 502);
    let snapshot = stack.snapshot("mock-a");
    assert_eq!(snapshot.state, "open");
    assert_eq!(snapshot.failures, 0);
    assert_eq!(snapshot.breaker_opens, 1);
    assert!(snapshot.open_remaining_ms > 0);
    assert_eq!(stack.mock_requests(0), 2);

    // Request 3: open breaker skips mock-a, no other candidate, clear 503.
    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 503);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "no_backend");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains("mock-a: breaker open"), "{message}");
    let decision = stack.last_decision();
    assert_eq!(decision.backend, None);
    assert_eq!(decision.attempts.len(), 0);
    assert_eq!(decision.skipped.len(), 1);
    assert_eq!(decision.skipped[0].backend, "mock-a");
    assert_eq!(decision.skipped[0].reason, "breaker open");
    assert_eq!(
        stack.mock_requests(0),
        2,
        "open breaker must not call mock-a"
    );

    // Wait open_ms: state becomes half-open. The probe fails and opens with a doubled wait.
    stack
        .wait_until("mock-a half-open", |s| {
            s.snapshot("mock-a").state == "half-open"
        })
        .await;
    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 502);
    let snapshot = stack.snapshot("mock-a");
    assert_eq!(snapshot.state, "open");
    assert_eq!(snapshot.breaker_opens, 2);
    assert!(
        snapshot.open_remaining_ms > 300,
        "wait must double from 300 ms, got {} ms",
        snapshot.open_remaining_ms
    );
    let decision = stack.last_decision();
    assert_eq!(decision.attempts.len(), 1);
    assert!(
        decision.attempts[0].probe,
        "half-open attempt must be marked as probe"
    );
    assert_eq!(decision.attempts[0].outcome, "failed");
    assert_eq!(stack.mock_requests(0), 3, "one probe was sent");

    // Recover mock-a. After the doubled wait, the probe succeeds and closes the breaker.
    stack.recover(0).await;
    stack
        .wait_until("mock-a half-open again", |s| {
            s.snapshot("mock-a").state == "half-open"
        })
        .await;
    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 200);
    let snapshot = stack.snapshot("mock-a");
    assert_eq!(snapshot.state, "closed");
    assert_eq!(snapshot.failures, 0);
    assert_eq!(snapshot.health_failures, 0);
    assert_eq!(snapshot.breaker_opens, 2);
    let decision = stack.last_decision();
    assert_eq!(decision.backend.as_deref(), Some("mock-a"));
    assert!(decision.attempts[0].probe);
    assert_eq!(decision.attempts[0].outcome, "success");
}

#[tokio::test]
async fn retry_falls_back_to_next_candidate_and_records_attempts() {
    let stack = TestStack::start(fast_config()).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"error_rate": 1.0})).await;

    let response = stack.chat(DEV_KEY, false, "hello").await;
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    let content = body["choices"][0]["message"]["content"]
        .as_str()
        .expect("content");
    assert!(content.starts_with("mock-b:"), "{content}");

    let decision = stack.last_decision();
    assert_eq!(decision.status, 200);
    assert_eq!(decision.alias, "chat-default");
    assert_eq!(decision.backend.as_deref(), Some("mock-b"));
    assert_eq!(decision.retries, 1);
    assert_eq!(decision.fallbacks_tried, vec!["mock-a".to_string()]);
    assert_eq!(decision.attempts.len(), 2);
    assert_eq!(decision.attempts[0].backend, "mock-a");
    assert_eq!(decision.attempts[0].outcome, "failed");
    assert!(
        decision.attempts[0]
            .reason
            .contains("upstream returned status 500"),
        "{}",
        decision.attempts[0].reason
    );
    assert_eq!(decision.attempts[1].backend, "mock-b");
    assert_eq!(decision.attempts[1].outcome, "success");
    assert_eq!(decision.wait_ms, 0);
    let line = decision.log_line();
    assert!(line.contains("\"retries\":1"), "{line}");
    assert!(line.contains("\"fallbacks_tried\":[\"mock-a\"]"), "{line}");
    assert!(line.contains("\"attempts\":["), "{line}");
    assert!(line.contains("\"wait_ms\":0"), "{line}");
    assert_eq!(stack.mock_requests(0), 1);
    assert_eq!(stack.mock_requests(1), 1);
    assert_eq!(stack.mock_requests(2), 0);
}

#[tokio::test]
async fn all_candidates_failing_returns_502_naming_backends() {
    let stack = TestStack::start(fast_config()).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"error_rate": 1.0})).await;
    stack.control(1, json!({"error_rate": 1.0})).await;

    let response = stack.chat(DEV_KEY, false, "hello").await;
    assert_eq!(response.status().as_u16(), 502);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "backend_failed");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains("mock-a"), "{message}");
    assert!(message.contains("mock-b"), "{message}");
    assert!(
        message.contains("upstream returned status 500"),
        "{message}"
    );

    let decision = stack.last_decision();
    assert_eq!(decision.status, 502);
    assert_eq!(decision.attempts.len(), 2);
    assert_eq!(decision.retries, 1);
    assert_eq!(decision.fallbacks_tried, vec!["mock-a".to_string()]);
    assert_eq!(decision.backend.as_deref(), Some("mock-b"));
    assert!(
        decision.reason.contains("all attempts failed"),
        "{}",
        decision.reason
    );
}

#[tokio::test]
async fn max_attempts_one_does_not_retry() {
    let text = fast_config().replace("max_attempts = 2", "max_attempts = 1");
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"error_rate": 1.0})).await;

    let response = stack.chat(DEV_KEY, false, "hello").await;
    assert_eq!(response.status().as_u16(), 502);
    let body: Value = response.json().await.expect("json");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains("mock-a"), "{message}");

    let decision = stack.last_decision();
    assert_eq!(decision.attempts.len(), 1);
    assert_eq!(decision.attempts[0].backend, "mock-a");
    assert_eq!(decision.retries, 0);
    assert!(decision.fallbacks_tried.is_empty());
    assert_eq!(stack.mock_requests(1), 0, "no retry when max_attempts is 1");
}

#[tokio::test]
async fn stream_failure_after_first_byte_is_partial_and_not_retried() {
    let text = fast_config().replace("max_attempts = 2", "max_attempts = 3");
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;
    stack
        .control(0, json!({"fail_after_chunks": 2, "chunk_ms": 30}))
        .await;

    let response = stack.chat(DEV_KEY, true, "stream please").await;
    assert_eq!(response.status().as_u16(), 200);
    let mut stream = response.bytes_stream();
    let mut received = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(bytes) => received.extend_from_slice(&bytes),
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&received).to_string();
    assert!(text.contains("mock-a:"), "{text}");
    assert!(
        text.contains("partial_failure"),
        "client must get a clear error: {text}"
    );
    assert!(text.contains("mock-a"), "{text}");
    assert!(
        text.contains("stream failed after the first byte"),
        "{text}"
    );

    let decision = stack.last_decision();
    assert!(decision.partial);
    assert_eq!(decision.status, 200);
    assert_eq!(decision.backend.as_deref(), Some("mock-a"));
    assert_eq!(decision.attempts.len(), 1);
    assert_eq!(decision.attempts[0].backend, "mock-a");
    assert_eq!(decision.attempts[0].outcome, "partial");
    assert_eq!(decision.retries, 0);
    assert!(
        decision
            .reason
            .contains("stream failed after the first byte"),
        "{}",
        decision.reason
    );
    assert_eq!(
        stack.mock_requests(1),
        0,
        "no retry after the first streamed byte"
    );
    assert_eq!(stack.mock_requests(2), 0);
}

#[tokio::test]
async fn stream_retries_on_next_candidate_before_first_byte() {
    let stack = TestStack::start(fast_config()).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"error_rate": 1.0})).await;

    let response = stack.chat(DEV_KEY, true, "stream please").await;
    assert_eq!(response.status().as_u16(), 200);
    let text = response.text().await.expect("stream body");
    assert!(text.contains("mock-b:"), "{text}");
    assert!(text.contains("data: [DONE]"), "{text}");

    let decision = stack.last_decision();
    assert!(!decision.partial);
    assert_eq!(decision.status, 200);
    assert_eq!(decision.backend.as_deref(), Some("mock-b"));
    assert_eq!(decision.retries, 1);
    assert_eq!(decision.fallbacks_tried, vec!["mock-a".to_string()]);
    assert_eq!(decision.attempts.len(), 2);
    assert_eq!(decision.attempts[0].outcome, "failed");
    assert_eq!(decision.attempts[1].backend, "mock-b");
    assert_eq!(decision.attempts[1].outcome, "success");
    assert_eq!(decision.completion_tokens, 8);
}

#[tokio::test]
async fn queue_full_returns_503_with_retry_after() {
    let text = fast_config()
        .replace("max_concurrent = 8", "max_concurrent = 1")
        .replace("queue_size = 64", "queue_size = 1")
        .replace("queue_timeout_ms = 2000", "queue_timeout_ms = 1000");
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"latency_ms": 400})).await;

    let first = spawn_request(&stack.client, &stack.gateway, DEV_KEY);
    tokio::time::sleep(Duration::from_millis(60)).await;
    let second = spawn_request(&stack.client, &stack.gateway, BATCH_KEY);
    tokio::time::sleep(Duration::from_millis(40)).await;

    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 503);
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    assert_eq!(
        retry_after.as_deref(),
        Some("2"),
        "Retry-After is 1 + queue_timeout/1000"
    );
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "queue_full");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains("queue is full"), "{message}");
    assert!(message.contains("1 waiting"), "{message}");

    let (status_a, _) = first.await.expect("first request");
    let (status_b, _) = second.await.expect("second request");
    assert_eq!(status_a, 200);
    assert_eq!(status_b, 200);

    let decision = stack
        .state
        .decisions
        .recent()
        .into_iter()
        .find(|d| d.status == 503)
        .expect("queue full decision must be recorded");
    assert!(
        decision.reason.contains("queue is full"),
        "{}",
        decision.reason
    );
    assert!(decision.attempts.is_empty());
    assert!(decision.log_line().contains("\"status\":503"));
}

#[tokio::test]
async fn queue_timeout_returns_503_and_logs_wait() {
    let text = fast_config()
        .replace("max_concurrent = 8", "max_concurrent = 1")
        .replace("queue_size = 64", "queue_size = 4")
        .replace("queue_timeout_ms = 2000", "queue_timeout_ms = 80")
        .replace("backend_timeout_ms = 1000", "backend_timeout_ms = 5000");
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"latency_ms": 350})).await;

    let first = spawn_request(&stack.client, &stack.gateway, DEV_KEY);
    tokio::time::sleep(Duration::from_millis(40)).await;

    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 503);
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    assert_eq!(retry_after.as_deref(), Some("1"));
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "queue_timeout");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(message.contains("waited"), "{message}");

    let decision = stack
        .state
        .decisions
        .recent()
        .into_iter()
        .find(|d| d.status == 503)
        .expect("queue timeout decision");
    assert!(decision.wait_ms >= 60, "wait_ms was {}", decision.wait_ms);
    assert!(decision.reason.contains("waited"), "{}", decision.reason);
    let line = decision.log_line();
    assert!(line.contains("\"wait_ms\":"), "{line}");
    assert!(!line.contains("\"wait_ms\":0"), "{line}");

    let (status_a, _) = first.await.expect("first request");
    assert_eq!(status_a, 200);
}

#[tokio::test]
async fn queue_serves_higher_priority_key_first() {
    let text = fast_config()
        .replace("max_concurrent = 8", "max_concurrent = 1")
        .replace("queue_size = 64", "queue_size = 4")
        .replace("queue_timeout_ms = 2000", "queue_timeout_ms = 3000")
        .replace("backend_timeout_ms = 1000", "backend_timeout_ms = 5000");
    let stack = TestStack::start(text).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"latency_ms": 250})).await;
    stack.control(1, json!({"latency_ms": 250})).await;
    stack.control(2, json!({"latency_ms": 250})).await;

    // First request holds the only slot. Then a low priority key queues,
    // then a high priority key queues behind it.
    let first = spawn_request(&stack.client, &stack.gateway, DEV_KEY);
    tokio::time::sleep(Duration::from_millis(40)).await;
    let low = spawn_request(&stack.client, &stack.gateway, BATCH_KEY);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let high = spawn_request(&stack.client, &stack.gateway, DEV_KEY);

    let (status_first, _) = first.await.expect("first");
    let (status_low, _) = low.await.expect("low priority");
    let (status_high, _) = high.await.expect("high priority");
    assert_eq!(status_first, 200);
    assert_eq!(status_low, 200);
    assert_eq!(status_high, 200);

    let decisions = stack.state.decisions.recent();
    assert_eq!(decisions.len(), 3);
    // The first request had no wait. The two queued requests are recorded in the
    // order they finished: the high priority key (dev, 5) before the low priority
    // key (batch, 1), even though batch arrived first.
    assert_eq!(decisions[0].wait_ms, 0);
    assert!(decisions[1].wait_ms > 0, "queued request must log its wait");
    assert!(decisions[2].wait_ms > 0, "queued request must log its wait");
    assert!(
        decisions[1].wait_ms < decisions[2].wait_ms,
        "high priority should wait less: high {} ms, low {} ms",
        decisions[1].wait_ms,
        decisions[2].wait_ms
    );
    assert!(
        decisions[1].latency_ms <= decisions[2].latency_ms + 50,
        "order of completion"
    );
    assert!(
        decisions[1].log_line().contains("\"wait_ms\":"),
        "log line must include the wait time"
    );
}

#[tokio::test]
async fn admin_status_reports_backend_health_and_breaker_fields() {
    let stack = TestStack::start(fast_config()).await;
    stack.wait_initial_health().await;
    stack.control(0, json!({"error_rate": 1.0})).await;
    let response = stack.chat(DEV_KEY, false, "hi").await;
    assert_eq!(response.status().as_u16(), 200);

    let login = stack
        .client
        .post(format!("{}/admin/api/login", stack.gateway))
        .json(&json!({"user": "admin", "password": ADMIN_PASSWORD}))
        .send()
        .await
        .expect("admin login");
    assert_eq!(login.status().as_u16(), 200);
    let cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("session cookie")
        .to_string();
    let response = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .header("Cookie", cookie)
        .send()
        .await
        .expect("admin status");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");

    let backends = body["backends"].as_array().expect("backends array");
    assert_eq!(backends.len(), 3);
    let names: Vec<&str> = backends
        .iter()
        .map(|b| b["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["mock-a", "mock-b", "mock-c"]);

    let mock_a = &backends[0];
    assert_eq!(mock_a["state"], "closed");
    assert_eq!(mock_a["failures"], 1);
    assert_eq!(mock_a["max_failures"], 2);
    assert_eq!(mock_a["health_failures"], 0);
    assert_eq!(mock_a["breaker_opens"], 0);
    assert!(mock_a["last_check_ms"].as_u64().is_some());
    assert_eq!(mock_a["last_check_ok"], true);
    assert!(mock_a["last_check_latency_ms"].as_u64().is_some());
    assert!(mock_a["rolling_latency_ms"].as_u64().is_some());
    assert!(mock_a["latency_samples"].as_u64().is_some());

    let mock_b = &backends[1];
    assert_eq!(mock_b["max_failures"], 2);
    assert!(mock_b["rolling_latency_ms"].as_u64().is_some());

    assert_eq!(body["queue"]["max_concurrent"], 8);
    assert_eq!(body["queue"]["queue_size"], 64);
    assert!(body["decisions"].as_array().is_some());
}
