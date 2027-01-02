use std::sync::Arc;
use std::time::Duration;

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
        let stack = TestStack {
            gateway: format!("http://{gateway_addr}"),
            state,
            client,
            mocks,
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

    fn mock_requests(&self, mock_index: usize) -> u64 {
        self.mocks[mock_index].1.snapshot().requests
    }

    async fn chat(&self, key: &str, alias: &str, content: &str) -> Response {
        self.client
            .post(format!("{}/v1/chat/completions", self.gateway))
            .bearer_auth(key)
            .json(&json!({
                "model": alias,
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

    async fn admin_status(&self) -> Value {
        let response = self
            .client
            .post(format!("{}/admin/api/login", self.gateway))
            .json(&json!({"user": "admin", "password": ADMIN_PASSWORD}))
            .send()
            .await
            .expect("admin login");
        assert_eq!(response.status().as_u16(), 200);
        let cookie = response
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .expect("session cookie")
            .to_string();
        let response = self
            .client
            .get(format!("{}/admin/api/status", self.gateway))
            .header("Cookie", cookie)
            .send()
            .await
            .expect("admin status");
        assert_eq!(response.status().as_u16(), 200);
        response.json().await.expect("json")
    }

    async fn metrics(&self) -> String {
        let response = self
            .client
            .get(format!("{}/metrics", self.gateway))
            .send()
            .await
            .expect("metrics request");
        assert_eq!(response.status().as_u16(), 200);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(
            content_type.starts_with("text/plain"),
            "content-type was {content_type}"
        );
        response.text().await.expect("metrics body")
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

/// Exact match: the line must start with the full metric text (name plus labels)
/// followed by a space and the numeric value.
fn metric_value(text: &str, metric: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(metric)?;
        if !rest.starts_with(' ') {
            return None;
        }
        rest.trim().parse::<f64>().ok()
    })
}

#[tokio::test]
async fn rate_limit_returns_429_with_retry_after_and_skips_backends() {
    let text = fast_config().replace("requests_per_minute = 10", "requests_per_minute = 2");
    let stack = TestStack::start(text).await;

    let first = stack.chat(BATCH_KEY, "chat-default", "one").await;
    assert_eq!(first.status().as_u16(), 200);
    let second = stack.chat(BATCH_KEY, "chat-default", "two").await;
    assert_eq!(second.status().as_u16(), 200);
    let calls_before = stack.mock_requests(0) + stack.mock_requests(1) + stack.mock_requests(2);

    let third = stack.chat(BATCH_KEY, "chat-default", "three").await;
    assert_eq!(third.status().as_u16(), 429);
    let retry_after = third
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .expect("Retry-After header with whole seconds");
    assert!(
        (1..=60).contains(&retry_after),
        "Retry-After was {retry_after}"
    );
    let body: Value = third.json().await.expect("json");
    let error = &body["error"];
    assert_eq!(error["type"], "rate_limit_error");
    assert_eq!(error["code"], "rate_limited");
    assert_eq!(error["key"], "batch");
    assert_eq!(error["limit"], "requests_per_minute");
    assert_eq!(error["limit_value"], 2);
    assert_eq!(error["used"], 2);
    assert_eq!(error["window"], "minute");
    assert_eq!(error["retry_after"], retry_after);
    let reset_at = error["reset_at_ms"].as_u64().expect("reset at");
    assert!(reset_at > 1_600_000_000_000, "reset_at_ms was {reset_at}");
    let message = error["message"].as_str().expect("message");
    assert!(message.contains("key `batch`"), "{message}");
    assert!(message.contains("requests_per_minute"), "{message}");
    assert!(message.contains("resets at"), "{message}");

    let calls_after = stack.mock_requests(0) + stack.mock_requests(1) + stack.mock_requests(2);
    assert_eq!(
        calls_after, calls_before,
        "the rate limited request must not reach any backend"
    );

    let decision = stack.last_decision();
    assert_eq!(decision.status, 429);
    assert!(decision.rate_limited);
    assert_eq!(decision.key, "batch");
    assert_eq!(decision.backend, None);
    assert!(decision.attempts.is_empty());
    assert!(decision.candidates.is_empty());
    assert!(
        decision.reason.contains("requests_per_minute"),
        "{}",
        decision.reason
    );
    let line = decision.log_line();
    assert!(line.contains("\"rate_limited\":true"), "{line}");
    assert!(line.contains("\"key\":\"batch\""), "{line}");

    // The dev key is not affected by the batch limit.
    let dev = stack.chat(DEV_KEY, "chat-default", "still fine").await;
    assert_eq!(dev.status().as_u16(), 200);

    let metrics = stack.metrics().await;
    assert_eq!(
        metric_value(
            &metrics,
            "router_requests_total{route=\"chat-default\",backend=\"none\",status=\"429\"}"
        ),
        Some(1.0),
        "{metrics}"
    );
    assert_eq!(
        metric_value(
            &metrics,
            "router_rate_limited_total{key=\"batch\",limit=\"requests_per_minute\"}"
        ),
        Some(1.0),
        "{metrics}"
    );
    assert_eq!(
        metric_value(
            &metrics,
            "router_requests_total{route=\"chat-default\",backend=\"none\",status=\"429\"}"
        ),
        Some(1.0)
    );
}

#[tokio::test]
async fn token_per_minute_limit_rejects_with_429() {
    // One reply uses 4 prompt tokens and 8 completion tokens = 12 tokens.
    let text = fast_config().replace("tokens_per_minute = 5000", "tokens_per_minute = 5");
    let stack = TestStack::start(text).await;

    let first = stack.chat(BATCH_KEY, "chat-default", "hello router").await;
    assert_eq!(first.status().as_u16(), 200);
    let decision = stack.last_decision();
    assert_eq!(decision.total_tokens, 12, "4 prompt + 8 completion");

    let second = stack.chat(BATCH_KEY, "chat-default", "hello router").await;
    assert_eq!(second.status().as_u16(), 429);
    let retry_after = second
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .expect("Retry-After header");
    assert!(
        (1..=60).contains(&retry_after),
        "Retry-After was {retry_after}"
    );
    let body: Value = second.json().await.expect("json");
    assert_eq!(body["error"]["key"], "batch");
    assert_eq!(body["error"]["limit"], "tokens_per_minute");
    assert_eq!(body["error"]["limit_value"], 5);
    assert_eq!(body["error"]["used"], 12);
    assert_eq!(body["error"]["window"], "minute");
    assert_eq!(body["error"]["retry_after"], retry_after);

    let decision = stack.last_decision();
    assert!(decision.rate_limited);
    assert!(
        decision.reason.contains("tokens_per_minute"),
        "{}",
        decision.reason
    );
    let metrics = stack.metrics().await;
    assert_eq!(
        metric_value(
            &metrics,
            "router_rate_limited_total{key=\"batch\",limit=\"tokens_per_minute\"}"
        ),
        Some(1.0),
        "{metrics}"
    );
}

#[tokio::test]
async fn daily_token_quota_rejects_with_day_reset() {
    let text = fast_config().replace("daily_token_quota = 20000", "daily_token_quota = 12");
    let stack = TestStack::start(text).await;

    let first = stack.chat(BATCH_KEY, "chat-default", "hello router").await;
    assert_eq!(first.status().as_u16(), 200);
    assert_eq!(stack.last_decision().total_tokens, 12);

    let second = stack.chat(BATCH_KEY, "chat-default", "hello router").await;
    assert_eq!(second.status().as_u16(), 429);
    let retry_after = second
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .expect("Retry-After header");
    assert!(
        (1..=86_400).contains(&retry_after),
        "Retry-After was {retry_after}"
    );
    let body: Value = second.json().await.expect("json");
    assert_eq!(body["error"]["limit"], "daily_token_quota");
    assert_eq!(body["error"]["window"], "day");
    assert_eq!(body["error"]["limit_value"], 12);
    assert_eq!(body["error"]["used"], 12);
    assert_eq!(body["error"]["retry_after"], retry_after);

    let decision = stack.last_decision();
    assert!(decision.rate_limited);
    assert_eq!(decision.backend, None);
    assert!(
        decision.reason.contains("daily_token_quota"),
        "{}",
        decision.reason
    );

    // Admin limits view shows the batch key over its daily quota.
    let status = stack.admin_status().await;
    let limits = status["limits"].as_array().expect("limits");
    let batch = limits
        .iter()
        .find(|l| l["key"] == "batch")
        .expect("batch limits");
    assert_eq!(batch["limits"]["daily_token_quota"], 12);
    assert_eq!(batch["used_daily_tokens"], 12);
    assert_eq!(batch["used_requests"], 1, "rejected request takes no slot");
    assert!(batch["day_reset_at_ms"].as_u64().is_some());
}

#[tokio::test]
async fn usage_and_cost_are_tracked_per_key_and_backend() {
    let stack = TestStack::start(fast_config()).await;

    let first = stack.chat(DEV_KEY, "chat-default", "hello router").await;
    assert_eq!(first.status().as_u16(), 200);
    let dev_decision = stack.last_decision();
    let dev_backend = dev_decision.backend.clone().expect("backend");
    let dev_cost_per_1k = match dev_backend.as_str() {
        "mock-a" => 0.20,
        "mock-b" => 0.50,
        _ => 1.50,
    };
    assert_eq!(dev_decision.prompt_tokens, 4);
    assert_eq!(dev_decision.completion_tokens, 8);
    assert_eq!(dev_decision.total_tokens, 12);
    let expected_dev_cost = 12.0 / 1000.0 * dev_cost_per_1k;
    assert!((dev_decision.cost_usd - expected_dev_cost).abs() < 1e-9);

    let second = stack.chat(BATCH_KEY, "chat-default", "hello router").await;
    assert_eq!(second.status().as_u16(), 200);
    let batch_decision = stack.last_decision();
    let batch_backend = batch_decision.backend.clone().expect("backend");
    let batch_cost_per_1k = match batch_backend.as_str() {
        "mock-a" => 0.20,
        "mock-b" => 0.50,
        _ => 1.50,
    };
    let expected_batch_cost = 12.0 / 1000.0 * batch_cost_per_1k;

    // A rate limited request adds no cost.
    let text = fast_config().replace("requests_per_minute = 10", "requests_per_minute = 1");
    let limited = TestStack::start(text).await;
    assert_eq!(
        limited
            .chat(BATCH_KEY, "chat-default", "one")
            .await
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        limited
            .chat(BATCH_KEY, "chat-default", "two")
            .await
            .status()
            .as_u16(),
        429
    );
    let limited_usage = &limited.admin_status().await["usage"];
    assert_eq!(
        limited_usage["since_start"]["requests"], 1,
        "429 adds no usage"
    );

    let status = stack.admin_status().await;
    let usage = &status["usage"];
    assert_eq!(usage["since_start"]["requests"], 2);
    assert_eq!(usage["since_start"]["tokens_in"], 8);
    assert_eq!(usage["since_start"]["tokens_out"], 16);
    let total_cost = usage["since_start"]["cost_usd"].as_f64().expect("cost");
    assert!(
        (total_cost - (expected_dev_cost + expected_batch_cost)).abs() < 1e-9,
        "total cost was {total_cost}"
    );

    let by_key = usage["by_key"].as_array().expect("by_key");
    let dev = by_key
        .iter()
        .find(|u| u["key"] == "dev")
        .expect("dev usage");
    assert_eq!(dev["requests"], 1);
    assert_eq!(dev["tokens_in"], 4);
    assert_eq!(dev["tokens_out"], 8);
    assert!((dev["cost_usd"].as_f64().unwrap() - expected_dev_cost).abs() < 1e-9);
    let batch = by_key
        .iter()
        .find(|u| u["key"] == "batch")
        .expect("batch usage");
    assert_eq!(batch["requests"], 1);
    assert!((batch["cost_usd"].as_f64().unwrap() - expected_batch_cost).abs() < 1e-9);

    let by_backend = usage["by_backend"].as_array().expect("by_backend");
    let dev_entry = by_backend
        .iter()
        .find(|u| u["backend"] == dev_backend.as_str())
        .expect("backend usage");
    assert_eq!(dev_entry["requests"], 1);
    assert!((dev_entry["cost_usd"].as_f64().unwrap() - expected_dev_cost).abs() < 1e-9);
    let batch_entry = by_backend
        .iter()
        .find(|u| u["backend"] == batch_backend.as_str())
        .expect("backend usage");
    assert!(batch_entry["requests"].as_u64().unwrap() >= 1);

    let days = usage["days"].as_array().expect("days");
    assert_eq!(days.len(), 1);
    assert_eq!(days[0]["requests"], 2);
    let day = days[0]["day"].as_str().expect("day");
    assert_eq!(day.len(), 10);
    assert_eq!(&day[4..5], "-");
    assert_eq!(&day[7..8], "-");

    // A request rejected before any backend adds no usage.
    let bad = stack.chat(DEV_KEY, "missing-alias", "x").await;
    assert_eq!(bad.status().as_u16(), 404);
    let status = stack.admin_status().await;
    assert_eq!(status["usage"]["since_start"]["requests"], 2);
}

#[tokio::test]
async fn metrics_scrape_shows_names_and_moves_after_requests() {
    let stack = TestStack::start(fast_config()).await;

    let before = stack.metrics().await;
    for name in [
        "router_requests_total",
        "router_request_duration_seconds",
        "router_tokens_total",
        "router_cost_usd_total",
        "router_breaker_state",
        "router_breaker_opens_total",
        "router_health_check_failures_total",
        "router_queue_depth",
        "router_queue_wait_seconds",
        "router_retries_total",
        "router_rate_limited_total",
    ] {
        assert!(
            before.contains(&format!("# TYPE {name} ")),
            "missing {name}"
        );
    }
    assert!(before.contains("router_breaker_state{backend=\"mock-a\"} 0"));
    assert!(before.contains("router_queue_depth{state=\"active\"} 0"));
    assert_eq!(
        metric_value(&before, "router_queue_wait_seconds_count"),
        Some(0.0)
    );

    // Normal success on mock-a.
    let ok = stack.chat(DEV_KEY, "chat-default", "hello router").await;
    assert_eq!(ok.status().as_u16(), 200);
    let decision = stack.last_decision();
    let backend = decision.backend.clone().expect("backend");
    let cost = decision.cost_usd;

    let after = stack.metrics().await;
    assert_eq!(
        metric_value(
            &after,
            &format!(
                "router_requests_total{{route=\"chat-default\",backend=\"{backend}\",status=\"200\"}}"
            )
        ),
        Some(1.0),
        "{after}"
    );
    let prompt_tokens: f64 = after
        .lines()
        .filter(|l| {
            l.starts_with("router_tokens_total{")
                && l.contains("key=\"dev\"")
                && l.contains(&format!("backend=\"{backend}\""))
                && l.contains("kind=\"prompt\"")
        })
        .filter_map(|l| l.split_whitespace().last()?.parse::<f64>().ok())
        .sum();
    assert_eq!(prompt_tokens, 4.0, "{after}");
    let completion_tokens: f64 = after
        .lines()
        .filter(|l| {
            l.starts_with("router_tokens_total{")
                && l.contains("key=\"dev\"")
                && l.contains(&format!("backend=\"{backend}\""))
                && l.contains("kind=\"completion\"")
        })
        .filter_map(|l| l.split_whitespace().last()?.parse::<f64>().ok())
        .sum();
    assert_eq!(completion_tokens, 8.0, "{after}");
    let cost_value = after
        .lines()
        .find(|l| {
            l.starts_with(&format!(
                "router_cost_usd_total{{key=\"dev\",backend=\"{backend}\"}}"
            ))
        })
        .and_then(|l| l.split_whitespace().last())
        .and_then(|v| v.parse::<f64>().ok())
        .expect("cost line");
    assert!((cost_value - cost).abs() < 1e-9, "{cost_value} vs {cost}");
    let duration_count: f64 = after
        .lines()
        .filter(|l| l.starts_with("router_request_duration_seconds_count{route=\"chat-default\"}"))
        .filter_map(|l| l.split_whitespace().last()?.parse::<f64>().ok())
        .sum();
    assert_eq!(duration_count, 1.0);
    let wait_count: f64 = after
        .lines()
        .filter(|l| l.starts_with("router_queue_wait_seconds_count"))
        .filter_map(|l| l.split_whitespace().last()?.parse::<f64>().ok())
        .sum();
    assert_eq!(wait_count, 1.0);

    // Fail mock-a and send requests until weighted round robin picks mock-a first:
    // the request then falls back to mock-b and the retries counter moves.
    stack.control(0, json!({"error_rate": 1.0})).await;
    let mut fallback_decision = None;
    let mut ok_count = 1u64;
    for _ in 0..6 {
        let response = stack.chat(DEV_KEY, "chat-default", "hello router").await;
        if response.status().as_u16() == 200 {
            ok_count += 1;
        }
        let decision = stack.last_decision();
        if decision.retries == 1 {
            fallback_decision = Some(decision);
            break;
        }
    }
    let fallback_decision = fallback_decision.expect("mock-a must be tried and fail once");
    assert_eq!(fallback_decision.status, 200);
    assert_eq!(
        fallback_decision.fallbacks_tried,
        vec!["mock-a".to_string()]
    );
    let fallback_backend = fallback_decision.backend.clone().expect("backend");
    assert_ne!(fallback_backend, "mock-a");

    let after_fallback = stack.metrics().await;
    assert_eq!(
        metric_value(
            &after_fallback,
            "router_retries_total{route=\"chat-default\",backend=\"mock-a\"}"
        ),
        Some(1.0),
        "{after_fallback}"
    );
    let fallback_backend_requests: f64 = after_fallback
        .lines()
        .filter(|l| {
            l.starts_with("router_requests_total{")
                && l.contains(&format!("backend=\"{fallback_backend}\""))
                && l.contains("status=\"200\"")
        })
        .filter_map(|l| l.split_whitespace().last()?.parse::<f64>().ok())
        .sum();
    assert!(fallback_backend_requests >= 2.0, "{after_fallback}");
    let total_tokens: f64 = after_fallback
        .lines()
        .filter(|l| l.starts_with("router_tokens_total{"))
        .filter_map(|l| l.split_whitespace().last()?.parse::<f64>().ok())
        .sum();
    assert_eq!(
        total_tokens,
        ok_count as f64 * 12.0,
        "each 200 uses 12 tokens"
    );
    assert!(
        after_fallback.contains("router_request_duration_seconds_count{route=\"chat-default\"} ")
    );
    // Breaker gauges exist for every backend.
    for name in ["mock-a", "mock-b", "mock-c"] {
        assert!(
            after_fallback.contains(&format!("router_breaker_state{{backend=\"{name}\"}} ")),
            "missing breaker gauge for {name}"
        );
        assert!(after_fallback.contains(&format!(
            "router_health_check_failures_total{{backend=\"{name}\"}} "
        )));
        assert!(after_fallback.contains(&format!(
            "router_breaker_opens_total{{backend=\"{name}\"}} "
        )));
    }
}

#[tokio::test]
async fn metrics_breaker_gauge_follows_open_and_closed_breaks() {
    let text = fast_config()
        .replace("max_attempts = 2", "max_attempts = 1")
        .replace(
            "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
            "weights = { \"mock-a\" = 1 }",
        );
    let stack = TestStack::start(text).await;
    stack.control(0, json!({"error_rate": 1.0})).await;

    // First failure: still closed.
    assert_eq!(
        stack
            .chat(DEV_KEY, "chat-default", "one")
            .await
            .status()
            .as_u16(),
        502
    );
    assert!(stack
        .metrics()
        .await
        .contains("router_breaker_state{backend=\"mock-a\"} 0"));
    // Second failure: breaker opens.
    assert_eq!(
        stack
            .chat(DEV_KEY, "chat-default", "two")
            .await
            .status()
            .as_u16(),
        502
    );
    let text = stack.metrics().await;
    assert!(
        text.contains("router_breaker_state{backend=\"mock-a\"} 2"),
        "{text}"
    );
    assert!(metric_value(&text, "router_breaker_opens_total{backend=\"mock-a\"}") == Some(1.0));

    // Wait for half-open (open_ms = 300 in the test config).
    stack
        .wait_until("mock-a half-open", |s| {
            s.state
                .runtime()
                .router
                .registry()
                .get("mock-a")
                .expect("backend")
                .snapshot(std::time::Instant::now())
                .state
                == "half-open"
        })
        .await;
    let text = stack.metrics().await;
    assert!(
        text.contains("router_breaker_state{backend=\"mock-a\"} 1"),
        "{text}"
    );
}

#[tokio::test]
async fn admin_dashboard_serves_and_status_has_new_fields() {
    let stack = TestStack::start(fast_config()).await;
    let ok = stack.chat(DEV_KEY, "chat-default", "hello router").await;
    assert_eq!(ok.status().as_u16(), 200);

    let page = stack
        .client
        .get(format!("{}/admin", stack.gateway))
        .send()
        .await
        .expect("admin page");
    assert_eq!(page.status().as_u16(), 200);
    let html = page.text().await.expect("html");
    for needle in [
        "Cost and tokens per key",
        "Cost and tokens per backend",
        "Usage per UTC day",
        "Key limits",
        "Last 20 requests",
        "Requests / min",
        "Error rate",
        "Traffic split",
        "Queue depth",
    ] {
        assert!(html.contains(needle), "dashboard must show `{needle}`");
    }
    let script = stack
        .client
        .get(format!("{}/admin/app.js", stack.gateway))
        .send()
        .await
        .expect("admin js");
    assert_eq!(script.status().as_u16(), 200);
    let js = script.text().await.expect("js");
    assert!(
        js.contains("slice(-20)"),
        "dashboard must show the last 20 decisions"
    );
    assert!(js.contains("used_daily_tokens"));
    assert!(js.contains("traffic_share"));
    let css = stack
        .client
        .get(format!("{}/admin/style.css", stack.gateway))
        .send()
        .await
        .expect("admin css");
    assert_eq!(css.status().as_u16(), 200);

    let status = stack.admin_status().await;

    let stats = &status["stats"];
    assert_eq!(stats["window_s"], 60);
    let stats_backends = stats["backends"].as_array().expect("stats backends");
    assert_eq!(stats_backends.len(), 3);
    let mock_a = &stats_backends[0];
    assert_eq!(mock_a["name"], "mock-a");
    assert_eq!(mock_a["requests_per_minute"], 1);
    assert_eq!(mock_a["errors"], 0);
    assert_eq!(mock_a["error_rate"], 0.0);
    assert_eq!(mock_a["traffic_share"], 1.0);
    assert!(mock_a["avg_latency_ms"].as_u64().is_some());
    assert!(stats_backends[1]["traffic_share"].as_f64().unwrap() < 1e-9);

    let limits = status["limits"].as_array().expect("limits");
    assert_eq!(limits.len(), 2);
    let dev = limits.iter().find(|l| l["key"] == "dev").expect("dev");
    assert_eq!(dev["limits"]["requests_per_minute"], 120);
    assert_eq!(dev["used_requests"], 1);
    assert_eq!(dev["used_tokens"], 12);
    assert_eq!(dev["used_daily_tokens"], 12);
    assert!(dev["minute_reset_at_ms"].as_u64().is_some());
    assert!(dev["day_reset_at_ms"].as_u64().is_some());

    let usage = &status["usage"];
    assert_eq!(usage["since_start"]["requests"], 1);
    assert_eq!(usage["since_start"]["tokens_in"], 4);
    assert_eq!(usage["since_start"]["tokens_out"], 8);
    assert!(usage["by_key"].as_array().is_some());
    assert!(usage["by_backend"].as_array().is_some());
    assert!(usage["days"].as_array().is_some());

    let decisions = status["decisions"].as_array().expect("decisions");
    let last = decisions.last().expect("last decision");
    assert_eq!(last["key"], "dev");
    assert_eq!(last["rate_limited"], false);
    assert!(last["ts_ms"].as_u64().is_some());
    let reason = last["reason"].as_str().expect("reason");
    assert!(!reason.contains('\n'), "reason must be one line: {reason}");
    assert!(reason.contains("route=chat,"), "{reason}");

    assert!(stack.metrics().await.contains("router_requests_total"));
}
