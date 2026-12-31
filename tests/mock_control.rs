use std::time::Duration;

use model_router_gateway::mock::{build_mock_app, MockBackend, MockOptions};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;

async fn start_mock(options: MockOptions) -> (String, Client) {
    let backend = MockBackend::new(options);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock addr");
    tokio::spawn(async move {
        axum::serve(listener, build_mock_app(backend))
            .await
            .expect("mock server");
    });
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("client");
    (format!("http://{addr}"), client)
}

fn test_options() -> MockOptions {
    MockOptions {
        name: "mock-test".to_string(),
        chunk_ms: 0,
        ..MockOptions::default()
    }
}

#[tokio::test]
async fn control_endpoint_hangs_and_recover_restores_health() {
    let (base, client) = start_mock(test_options()).await;

    let status = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("health")
        .status()
        .as_u16();
    assert_eq!(status, 200);

    let response = client
        .post(format!("{base}/control"))
        .json(&json!({"hang": true, "latency_ms": 25}))
        .send()
        .await
        .expect("control");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["hang"], true);
    assert_eq!(body["latency_ms"], 25);

    let status = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("health")
        .status()
        .as_u16();
    assert_eq!(status, 503, "health must report 503 while hanging");

    let response = client
        .post(format!("{base}/control/recover"))
        .send()
        .await
        .expect("recover");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["hang"], false);
    assert_eq!(body["error_rate"], 0.0);

    let status = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("health")
        .status()
        .as_u16();
    assert_eq!(status, 200, "health must recover");
}

#[tokio::test]
async fn control_endpoint_rejects_bad_values() {
    let (base, client) = start_mock(test_options()).await;
    let response = client
        .post(format!("{base}/control"))
        .json(&json!({"error_rate": 2.0}))
        .send()
        .await
        .expect("control");
    assert_eq!(response.status().as_u16(), 400);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "bad_control_value");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("error_rate"));
}

#[tokio::test]
async fn error_rate_one_returns_500_with_mock_failure() {
    let (base, client) = start_mock(test_options()).await;
    let response = client
        .post(format!("{base}/control"))
        .json(&json!({"error_rate": 1.0}))
        .send()
        .await
        .expect("control");
    assert_eq!(response.status().as_u16(), 200);

    let response = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "chat-default", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .expect("chat");
    assert_eq!(response.status().as_u16(), 500);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "mock_failure");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("mock-test"));
}

#[tokio::test]
async fn non_stream_response_has_usage_and_all_words() {
    let (base, client) = start_mock(test_options()).await;
    let response = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "chat-default", "messages": [{"role": "user", "content": "hello there"}]}))
        .send()
        .await
        .expect("chat");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("json");
    let content = body["choices"][0]["message"]["content"]
        .as_str()
        .expect("content");
    assert!(content.starts_with("mock-test:"), "{content}");
    assert_eq!(body["usage"]["completion_tokens"], 8);
    assert!(body["usage"]["prompt_tokens"].as_u64().unwrap_or(0) > 0);
}

#[tokio::test]
async fn stream_response_sends_tokens_and_done_marker() {
    let (base, client) = start_mock(test_options()).await;
    let response = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({"model": "chat-default", "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .expect("chat");
    assert_eq!(response.status().as_u16(), 200);
    let text = response.text().await.expect("stream body");
    assert!(text.contains("chat.completion.chunk"), "{text}");
    assert!(text.contains("data: [DONE]"), "{text}");
    let content_chunks = text
        .lines()
        .filter(|line| line.contains("\"content\":\"") && !line.contains("\"content\":\"\""))
        .count();
    assert_eq!(content_chunks, 8, "one content chunk per word");
}
