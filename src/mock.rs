use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router as AxumRouter};
use bytes::Bytes;
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::router::estimate_prompt_tokens;

/// Startup options for one mock backend.
#[derive(Debug, Clone)]
pub struct MockOptions {
    pub name: String,
    pub latency_ms: u64,
    pub error_rate: f64,
    pub hang: bool,
    pub recover_after_ms: Option<u64>,
    pub chunk_ms: u64,
    pub words_per_reply: usize,
    pub fail_after_chunks: Option<u32>,
}

impl Default for MockOptions {
    fn default() -> Self {
        MockOptions {
            name: "mock".to_string(),
            latency_ms: 0,
            error_rate: 0.0,
            hang: false,
            recover_after_ms: None,
            chunk_ms: 20,
            words_per_reply: 8,
            fail_after_chunks: None,
        }
    }
}

/// State of the mock backend as seen by the control endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MockStateJson {
    pub name: String,
    pub latency_ms: u64,
    pub error_rate: f64,
    pub hang: bool,
    pub chunk_ms: u64,
    pub words_per_reply: usize,
    pub fail_after_chunks: Option<u32>,
    pub requests: u64,
}

/// Change values at runtime through POST /control or POST /control/recover.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockPatch {
    pub latency_ms: Option<u64>,
    pub error_rate: Option<f64>,
    pub hang: Option<bool>,
    pub chunk_ms: Option<u64>,
    pub words_per_reply: Option<usize>,
    pub fail_after_chunks: Option<u32>,
}

struct Inner {
    latency_ms: u64,
    error_rate: f64,
    hang: bool,
    chunk_ms: u64,
    words_per_reply: usize,
    fail_after_chunks: Option<u32>,
    requests: u64,
}

pub struct MockBackend {
    name: String,
    inner: Mutex<Inner>,
    rng: AtomicU64,
    ids: AtomicU64,
}

impl MockBackend {
    pub fn new(options: MockOptions) -> Arc<MockBackend> {
        let backend = Arc::new(MockBackend {
            name: options.name,
            inner: Mutex::new(Inner {
                latency_ms: options.latency_ms,
                error_rate: options.error_rate,
                hang: options.hang,
                chunk_ms: options.chunk_ms,
                words_per_reply: options.words_per_reply.clamp(1, 64),
                fail_after_chunks: options.fail_after_chunks,
                requests: 0,
            }),
            rng: AtomicU64::new(0x2545_F491_4F6C_DD1D),
            ids: AtomicU64::new(0),
        });
        if let Some(delay) = options.recover_after_ms {
            let weak = Arc::downgrade(&backend);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if let Some(backend) = weak.upgrade() {
                    backend.recover();
                }
            });
        }
        backend
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn snapshot_inner(&self, inner: &Inner) -> MockStateJson {
        MockStateJson {
            name: self.name.clone(),
            latency_ms: inner.latency_ms,
            error_rate: inner.error_rate,
            hang: inner.hang,
            chunk_ms: inner.chunk_ms,
            words_per_reply: inner.words_per_reply,
            fail_after_chunks: inner.fail_after_chunks,
            requests: inner.requests,
        }
    }

    pub fn snapshot(&self) -> MockStateJson {
        let inner = self.lock();
        self.snapshot_inner(&inner)
    }

    fn begin_request(&self) -> MockStateJson {
        let mut inner = self.lock();
        inner.requests += 1;
        self.snapshot_inner(&inner)
    }

    fn is_hanging(&self) -> bool {
        self.lock().hang
    }

    pub fn apply(&self, patch: &MockPatch) -> Result<MockStateJson, String> {
        let mut inner = self.lock();
        if let Some(rate) = patch.error_rate {
            if !(0.0..=1.0).contains(&rate) {
                return Err(format!(
                    "error_rate must be between 0.0 and 1.0, got {rate}"
                ));
            }
            inner.error_rate = rate;
        }
        if let Some(latency) = patch.latency_ms {
            if latency > 600_000 {
                return Err("latency_ms must be at most 600000".to_string());
            }
            inner.latency_ms = latency;
        }
        if let Some(hang) = patch.hang {
            inner.hang = hang;
        }
        if let Some(chunk_ms) = patch.chunk_ms {
            if chunk_ms > 60_000 {
                return Err("chunk_ms must be at most 60000".to_string());
            }
            inner.chunk_ms = chunk_ms;
        }
        if let Some(words) = patch.words_per_reply {
            if !(1..=64).contains(&words) {
                return Err("words_per_reply must be between 1 and 64".to_string());
            }
            inner.words_per_reply = words;
        }
        if let Some(chunks) = patch.fail_after_chunks {
            if chunks > 64 {
                return Err("fail_after_chunks must be at most 64".to_string());
            }
            inner.fail_after_chunks = Some(chunks);
        }
        Ok(self.snapshot_inner(&inner))
    }

    /// Clear failure modes: stop hanging, set error rate to zero, stop breaking streams.
    pub fn recover(&self) -> MockStateJson {
        let mut inner = self.lock();
        inner.hang = false;
        inner.error_rate = 0.0;
        inner.fail_after_chunks = None;
        self.snapshot_inner(&inner)
    }

    fn roll_error(&self) -> bool {
        let rate = self.lock().error_rate;
        if rate <= 0.0 {
            return false;
        }
        if rate >= 1.0 {
            return true;
        }
        let mut x = self.rng.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
            ^ SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| u64::from(d.subsec_nanos()))
                .unwrap_or_default();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let fraction =
            ((x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64) / ((1u64 << 53) as f64);
        fraction < rate
    }

    fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed) + 1
    }
}

pub fn build_mock_app(backend: Arc<MockBackend>) -> AxumRouter {
    AxumRouter::new()
        .route("/health", get(mock_health))
        .route("/control", get(control_get).post(control_set))
        .route("/control/recover", post(control_recover))
        .route("/v1/models", get(mock_models))
        .route("/v1/chat/completions", post(mock_chat))
        .with_state(backend)
}

/// Bind and serve one mock backend.
pub async fn run(backend: Arc<MockBackend>, addr: SocketAddr) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, build_mock_app(backend)).await
}

async fn mock_health(State(backend): State<Arc<MockBackend>>) -> Response {
    let snapshot = backend.snapshot();
    if snapshot.hang {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status": "hanging", "name": snapshot.name})),
        )
            .into_response()
    } else {
        Json(json!({"status": "ok", "name": snapshot.name})).into_response()
    }
}

async fn control_get(State(backend): State<Arc<MockBackend>>) -> Json<MockStateJson> {
    Json(backend.snapshot())
}

async fn control_set(
    State(backend): State<Arc<MockBackend>>,
    Json(patch): Json<MockPatch>,
) -> Response {
    match backend.apply(&patch) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(message) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": {"message": message, "type": "invalid_request_error", "code": "bad_control_value"}})),
        )
            .into_response(),
    }
}

async fn control_recover(State(backend): State<Arc<MockBackend>>) -> Json<MockStateJson> {
    Json(backend.recover())
}

async fn mock_models(State(backend): State<Arc<MockBackend>>) -> Json<Value> {
    Json(json!({
        "object": "list",
        "data": [{"id": format!("{}-model", backend.name), "object": "model", "owned_by": backend.name}]
    }))
}

fn build_words(name: &str, count: usize) -> Vec<String> {
    let bank = [
        "hello", "from", "the", "router", "test", "stream", "token", "done",
    ];
    let count = count.clamp(1, 64);
    let mut words = Vec::with_capacity(count);
    if count == 1 {
        words.push(format!("{name}:"));
        return words;
    }
    words.push(format!("{name}:"));
    words.push("hello".to_string());
    for i in 2..count {
        words.push(bank[i % bank.len()].to_string());
    }
    words
}

fn sse_data(value: &Value) -> String {
    format!("data: {value}\n\n")
}

struct MockStreamState {
    id: String,
    created: u64,
    model: String,
    words: Vec<String>,
    step: usize,
    include_usage: bool,
    prompt_tokens: u32,
    completion_tokens: u32,
    chunk_ms: u64,
    fail_after_chunks: Option<u32>,
    failed: bool,
}

async fn mock_chat(State(backend): State<Arc<MockBackend>>, body: Bytes) -> Response {
    let snapshot = backend.begin_request();
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    if snapshot.hang {
        while backend.is_hanging() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    if snapshot.latency_ms > 0 {
        tokio::time::sleep(Duration::from_millis(snapshot.latency_ms)).await;
    }
    if backend.roll_error() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": {
                    "message": format!("mock backend {} injected a failure", snapshot.name),
                    "type": "server_error",
                    "code": "mock_failure"
                }
            })),
        )
            .into_response();
    }

    let model = payload
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("mock-model")
        .to_string();
    let stream = payload
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);
    let prompt_tokens = estimate_prompt_tokens(&payload);
    let words = build_words(&snapshot.name, snapshot.words_per_reply);
    let completion_tokens = words.len() as u32;
    let id = format!("chatcmpl-{}-{}", snapshot.name, backend.next_id());
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();

    if !stream {
        let content = words.join(" ");
        let response = json!({
            "id": id,
            "object": "chat.completion",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
                "total_tokens": prompt_tokens + completion_tokens
            }
        });
        return Json(response).into_response();
    }

    let include_usage = payload
        .pointer("/stream_options/include_usage")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let initial = MockStreamState {
        id,
        created,
        model,
        words,
        step: 0,
        include_usage,
        prompt_tokens,
        completion_tokens,
        chunk_ms: snapshot.chunk_ms,
        fail_after_chunks: snapshot.fail_after_chunks,
        failed: false,
    };

    let body_stream = stream::unfold(initial, |mut st| async move {
        if st.failed {
            return None;
        }
        if let Some(limit) = st.fail_after_chunks {
            if st.step == limit as usize + 1 {
                st.failed = true;
                return Some((Err(std::io::Error::other("mock stream failure")), st));
            }
        }
        let word_count = st.words.len();
        let usage_step = if st.include_usage {
            word_count + 2
        } else {
            usize::MAX
        };
        let done_step = word_count + 2 + usize::from(st.include_usage);
        if st.step > done_step {
            return None;
        }
        if st.chunk_ms > 0 && st.step > 0 && st.step < done_step {
            tokio::time::sleep(Duration::from_millis(st.chunk_ms)).await;
        }
        let text = if st.step == 0 {
            sse_data(&json!({
                "id": st.id,
                "object": "chat.completion.chunk",
                "created": st.created,
                "model": st.model,
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": null}]
            }))
        } else if st.step <= word_count {
            let word = &st.words[st.step - 1];
            let content = if st.step == 1 {
                word.clone()
            } else {
                format!(" {word}")
            };
            sse_data(&json!({
                "id": st.id,
                "object": "chat.completion.chunk",
                "created": st.created,
                "model": st.model,
                "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": null}]
            }))
        } else if st.step == word_count + 1 {
            sse_data(&json!({
                "id": st.id,
                "object": "chat.completion.chunk",
                "created": st.created,
                "model": st.model,
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            }))
        } else if st.step == usage_step {
            sse_data(&json!({
                "id": st.id,
                "object": "chat.completion.chunk",
                "created": st.created,
                "model": st.model,
                "choices": [],
                "usage": {
                    "prompt_tokens": st.prompt_tokens,
                    "completion_tokens": st.completion_tokens,
                    "total_tokens": st.prompt_tokens + st.completion_tokens
                }
            }))
        } else {
            "data: [DONE]\n\n".to_string()
        };
        st.step += 1;
        Some((Ok::<Bytes, std::io::Error>(Bytes::from(text)), st))
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
