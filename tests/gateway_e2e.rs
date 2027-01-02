mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use model_router_gateway::auth::{ApiKey, RuntimeAuth};
use model_router_gateway::config::Config;
use model_router_gateway::mock::{build_mock_app, MockBackend, MockOptions};
use model_router_gateway::server::{build_app, AppState};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;

const API_KEY: &str = "test-key-123";
const ADMIN_PASSWORD: &str = "admin-secret-123";

struct Stack {
    gateway: String,
    state: Arc<AppState>,
    client: Client,
}

async fn start_stack() -> Stack {
    start_stack_with(0, 5).await
}

async fn start_stack_with(chunk_ms: u64, words_per_reply: usize) -> Stack {
    // Mock backend on an ephemeral port.
    let mock = MockBackend::new(MockOptions {
        name: "mock-a".to_string(),
        chunk_ms,
        words_per_reply,
        ..MockOptions::default()
    });
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_addr = mock_listener.local_addr().expect("mock addr");
    tokio::spawn(async move {
        axum::serve(mock_listener, build_mock_app(mock))
            .await
            .expect("mock server");
    });

    // Config: one alias with one backend that points to the mock.
    let text = common::base_config()
        .replace("http://127.0.0.1:9001", &format!("http://{mock_addr}"))
        .replace(
            "backends = [\"mock-a\", \"mock-b\"]",
            "backends = [\"mock-a\"]",
        )
        .replace(
            "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
            "weights = { \"mock-a\" = 1 }",
        );
    let config = Config::parse(&text).expect("test config must be valid");
    let auth = RuntimeAuth {
        api_keys: vec![ApiKey {
            key: API_KEY.to_string(),
            name: "test".to_string(),
        }],
        admin_password: Some(ADMIN_PASSWORD.to_string()),
        backend_keys: Default::default(),
    };
    let state = AppState::new(config, auth).expect("state");
    let gateway_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gateway");
    let gateway_addr: SocketAddr = gateway_listener.local_addr().expect("gateway addr");
    let app_state = state.clone();
    tokio::spawn(async move {
        axum::serve(
            gateway_listener,
            build_app(app_state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("gateway server");
    });

    Stack {
        gateway: format!("http://{gateway_addr}"),
        state,
        client: Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client"),
    }
}

#[tokio::test]
async fn healthz_returns_ok_without_auth() {
    let stack = start_stack().await;
    let response = stack
        .client
        .get(format!("{}/healthz", stack.gateway))
        .send()
        .await
        .expect("healthz");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn models_endpoint_requires_api_key() {
    let stack = start_stack().await;
    let response = stack
        .client
        .get(format!("{}/v1/models", stack.gateway))
        .send()
        .await
        .expect("models");
    assert_eq!(response.status().as_u16(), 401);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "invalid_api_key");
}

#[tokio::test]
async fn models_endpoint_lists_configured_aliases() {
    let stack = start_stack().await;
    let response = stack
        .client
        .get(format!("{}/v1/models", stack.gateway))
        .bearer_auth(API_KEY)
        .send()
        .await
        .expect("models");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"][0]["id"], "chat-default");
}

#[tokio::test]
async fn chat_non_stream_proxies_end_to_end_and_records_decision() {
    let stack = start_stack().await;
    let response = stack
        .client
        .post(format!("{}/v1/chat/completions", stack.gateway))
        .bearer_auth(API_KEY)
        .json(&json!({
            "model": "chat-default",
            "messages": [{"role": "user", "content": "Hello router, who answers?"}]
        }))
        .send()
        .await
        .expect("chat");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    let content = body["choices"][0]["message"]["content"]
        .as_str()
        .expect("content");
    assert!(content.starts_with("mock-a:"), "{content}");
    assert_eq!(body["usage"]["completion_tokens"], 5);
    assert!(body["usage"]["prompt_tokens"].as_u64().unwrap_or(0) > 0);

    let decisions = stack.state.decisions.recent();
    assert_eq!(decisions.len(), 1);
    let decision = &decisions[0];
    assert_eq!(decision.alias, "chat-default");
    assert_eq!(decision.backend.as_deref(), Some("mock-a"));
    assert_eq!(decision.status, 200);
    assert!(decision.request_id.starts_with("req-"));
    assert!(
        decision.reason.contains("route=chat"),
        "{}",
        decision.reason
    );
    assert!(!decision.candidates.is_empty());
    assert_eq!(decision.candidates[0].backend, "mock-a");
    let prompt = body["usage"]["prompt_tokens"].as_u64().expect("prompt") as u32;
    assert_eq!(
        decision.total_tokens,
        prompt + 5,
        "prompt and completion tokens must be counted"
    );
    assert!(decision.cost_usd > 0.0, "cost must be recorded");
    let expected_cost = ((f64::from(decision.total_tokens) / 1000.0) * 0.20 * 1e8).round() / 1e8;
    assert!((decision.cost_usd - expected_cost).abs() < 1e-12);
}

#[tokio::test]
async fn chat_stream_proxies_sse_and_counts_tokens() {
    let stack = start_stack().await;
    let response = stack
        .client
        .post(format!("{}/v1/chat/completions", stack.gateway))
        .bearer_auth(API_KEY)
        .json(&json!({
            "model": "chat-default",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream a short reply"}]
        }))
        .send()
        .await
        .expect("stream chat");
    assert_eq!(response.status().as_u16(), 200);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "{content_type}"
    );
    let text = response.text().await.expect("stream body");
    assert!(text.contains("chat.completion.chunk"), "{text}");
    assert!(text.contains("mock-a:"), "{text}");
    assert!(text.contains("data: [DONE]"), "{text}");
    let content_chunks = text
        .lines()
        .filter(|line| line.contains("\"content\":\"") && !line.contains("\"content\":\"\""))
        .count();
    assert_eq!(content_chunks, 5, "all streamed tokens must pass through");

    let decisions = stack.state.decisions.recent();
    assert_eq!(
        decisions.len(),
        1,
        "decision is written when the stream ends"
    );
    let decision = &decisions[0];
    assert_eq!(decision.status, 200);
    assert_eq!(decision.completion_tokens, 5);
    assert!(decision.prompt_tokens > 0);
    assert_eq!(
        decision.total_tokens,
        decision.prompt_tokens + decision.completion_tokens
    );
    assert!(decision.cost_usd > 0.0);
}

#[tokio::test]
async fn chat_stream_records_decision_when_client_closes_early() {
    use futures_util::StreamExt;

    let stack = start_stack_with(30, 30).await;
    let response = stack
        .client
        .post(format!("{}/v1/chat/completions", stack.gateway))
        .bearer_auth(API_KEY)
        .json(&json!({
            "model": "chat-default",
            "stream": true,
            "messages": [{"role": "user", "content": "Stream a long reply"}]
        }))
        .send()
        .await
        .expect("stream chat");
    assert_eq!(response.status().as_u16(), 200);
    let mut body = response.bytes_stream();
    let first = body
        .next()
        .await
        .expect("first chunk")
        .expect("first chunk bytes");
    assert!(!first.is_empty());
    drop(body);

    let mut found = None;
    for _ in 0..40 {
        if let Some(decision) = stack.state.decisions.recent().into_iter().next() {
            found = Some(decision);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let decision = found.expect("decision must be recorded after an early close");
    assert_eq!(decision.status, 200);
    assert!(decision.completion_tokens < 30, "stream was cut short");
    assert!(
        decision
            .reason
            .contains("ended before the upstream finished"),
        "{}",
        decision.reason
    );
}

#[tokio::test]
async fn unknown_model_returns_404_and_is_logged() {
    let stack = start_stack().await;
    let response = stack
        .client
        .post(format!("{}/v1/chat/completions", stack.gateway))
        .bearer_auth(API_KEY)
        .json(&json!({
            "model": "ghost",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .expect("chat");
    assert_eq!(response.status().as_u16(), 404);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "model_not_found");

    let decisions = stack.state.decisions.recent();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].backend, None);
    assert_eq!(decisions[0].status, 404);
    assert!(
        decisions[0].reason.contains("ghost"),
        "{}",
        decisions[0].reason
    );
}

#[tokio::test]
async fn admin_status_requires_login_cookie() {
    let stack = start_stack().await;
    let response = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .send()
        .await
        .expect("status");
    assert_eq!(response.status().as_u16(), 401);

    let wrong = stack
        .client
        .post(format!("{}/admin/api/login", stack.gateway))
        .json(&json!({"user": "admin", "password": "wrong-password"}))
        .send()
        .await
        .expect("login");
    assert_eq!(wrong.status().as_u16(), 401);

    let login = stack
        .client
        .post(format!("{}/admin/api/login", stack.gateway))
        .json(&json!({"user": "admin", "password": ADMIN_PASSWORD}))
        .send()
        .await
        .expect("login");
    assert_eq!(login.status().as_u16(), 200);
    let cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("session cookie")
        .to_string();
    let ok = stack
        .client
        .get(format!("{}/admin/api/status", stack.gateway))
        .header("Cookie", cookie)
        .send()
        .await
        .expect("status");
    assert_eq!(ok.status().as_u16(), 200);
    let body: Value = ok.json().await.expect("json");
    assert_eq!(body["gateway"], "model-router-gateway");
    assert!(body["decisions"].is_array());
    assert_eq!(body["routes"][0]["alias"], "chat-default");
}

#[tokio::test]
async fn root_landing_page_is_served_without_auth() {
    let stack = start_stack().await;
    let response = stack
        .client
        .get(format!("{}/", stack.gateway))
        .send()
        .await
        .expect("root");
    assert_eq!(response.status().as_u16(), 200);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(content_type.starts_with("text/html"), "{content_type}");
    let body = response.text().await.expect("html");
    assert!(body.contains("Model Router Gateway"), "{body}");
    assert!(body.contains("/healthz"), "{body}");
    assert!(body.contains("href=\"/admin\""), "{body}");
}

#[tokio::test]
async fn admin_page_is_served() {
    let stack = start_stack().await;
    let response = stack
        .client
        .get(format!("{}/admin", stack.gateway))
        .send()
        .await
        .expect("admin");
    assert_eq!(response.status().as_u16(), 200);
    let body = response.text().await.expect("html");
    assert!(body.contains("Model Router Gateway"), "{body}");
    assert!(body.contains("/admin/app.js"), "{body}");
}
