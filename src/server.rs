use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router as AxumRouter};
use base64::Engine;
use bytes::Bytes;
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{json, Value};

use crate::auth::RuntimeAuth;
use crate::config::{BackendConfig, Config, RequestType};
use crate::decision::{now_ms, Candidate, DecisionLog, RoutingDecision};
use crate::router::{self, Router};

const ADMIN_HTML: &str = include_str!("../static/index.html");
const ADMIN_CSS: &str = include_str!("../static/style.css");
const ADMIN_JS: &str = include_str!("../static/app.js");

/// Shared gateway state. Everything lives in this process.
pub struct AppState {
    pub config: Arc<Config>,
    pub router: Router,
    pub decisions: DecisionLog,
    pub client: reqwest::Client,
    pub auth: RuntimeAuth,
    backends: HashMap<String, BackendConfig>,
    request_counter: AtomicU64,
    started: Instant,
}

impl AppState {
    pub fn new(config: Config, auth: RuntimeAuth) -> Result<Arc<AppState>, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(config.timeouts.connect_timeout_ms))
            .build()
            .map_err(|e| format!("timeouts: cannot build the HTTP client: {e}"))?;
        let router = Router::new(&config);
        let backends = config
            .backends
            .iter()
            .map(|b| (b.name.clone(), b.clone()))
            .collect();
        Ok(Arc::new(AppState {
            config: Arc::new(config),
            router,
            decisions: DecisionLog::new(),
            client,
            auth,
            backends,
            request_counter: AtomicU64::new(0),
            started: Instant::now(),
        }))
    }

    fn next_request_id(&self) -> String {
        let n = self.request_counter.fetch_add(1, Ordering::Relaxed) + 1;
        format!("req-{:x}-{:04x}", now_ms(), n & 0xffff)
    }
}

pub fn build_app(state: Arc<AppState>) -> AxumRouter {
    AxumRouter::new()
        .route("/healthz", get(healthz))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/admin", get(admin_index))
        .route("/admin/", get(admin_index))
        .route("/admin/style.css", get(admin_css))
        .route("/admin/app.js", get(admin_js))
        .route("/admin/api/status", get(admin_status))
        .with_state(state)
}

/// Bind and serve the gateway.
pub async fn run(state: Arc<AppState>, addr: SocketAddr) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, build_app(state)).await
}

fn api_error(status: StatusCode, message: &str, code: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {"message": message, "type": "invalid_request_error", "code": code}
        })),
    )
        .into_response()
}

fn error_code_for(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => "invalid_api_key",
        StatusCode::NOT_FOUND => "model_not_found",
        StatusCode::BAD_REQUEST => "invalid_request",
        StatusCode::SERVICE_UNAVAILABLE => "no_backend",
        StatusCode::GATEWAY_TIMEOUT => "upstream_timeout",
        StatusCode::BAD_GATEWAY => "upstream_error",
        _ => "request_failed",
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

fn check_api_key(state: &AppState, headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let Some(token) = bearer_token(headers) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            "missing Authorization: Bearer <api key> header".to_string(),
        ));
    };
    if state.auth.find_key(token).is_some() {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "unknown API key".to_string()))
    }
}

fn check_admin(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let raw = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ok = raw
        .strip_prefix("Basic ")
        .and_then(|b64| {
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .ok()
        })
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|pair| {
            let (user, password) = pair.split_once(':').unwrap_or(("", ""));
            user == state.config.server.admin_user && password == state.auth.admin_password
        });
    if ok {
        Ok(())
    } else {
        let mut response = api_error(
            StatusCode::UNAUTHORIZED,
            "admin login required",
            "unauthorized",
        );
        let _ = response.headers_mut().insert(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"admin\""),
        );
        Err(response)
    }
}

async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok", "service": "model-router-gateway"}))
}

async fn list_models(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err((status, message)) = check_api_key(&state, &headers) {
        return api_error(status, &message, error_code_for(status));
    }
    let data: Vec<Value> = state
        .config
        .aliases
        .iter()
        .map(|alias| {
            json!({
                "id": alias.name,
                "object": "model",
                "created": 0,
                "owned_by": "model-router-gateway"
            })
        })
        .collect();
    Json(json!({"object": "list", "data": data})).into_response()
}

async fn admin_index() -> Html<&'static str> {
    Html(ADMIN_HTML)
}

async fn admin_css() -> Response {
    ([(CONTENT_TYPE, "text/css; charset=utf-8")], ADMIN_CSS).into_response()
}

async fn admin_js() -> Response {
    (
        [(CONTENT_TYPE, "application/javascript; charset=utf-8")],
        ADMIN_JS,
    )
        .into_response()
}

async fn admin_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&state, &headers) {
        return response;
    }
    let config = &state.config;
    let aliases: Vec<Value> = config
        .aliases
        .iter()
        .map(|alias| json!({"name": alias.name, "backends": alias.backends}))
        .collect();
    let routes: Vec<Value> = config
        .routes
        .iter()
        .map(|route| {
            json!({
                "alias": route.alias,
                "request_type": route.request_type.as_str(),
                "max_cost_per_1k_tokens": route.max_cost_per_1k_tokens,
                "latency_target_ms": route.latency_target_ms,
                "weights": route.weights
            })
        })
        .collect();
    Json(json!({
        "gateway": "model-router-gateway",
        "uptime_s": state.started.elapsed().as_secs(),
        "aliases": aliases,
        "routes": routes,
        "decisions": state.decisions.recent()
    }))
    .into_response()
}

/// Context kept while one chat request is routed and proxied.
#[derive(Clone)]
struct DecisionContext {
    request_id: String,
    alias: String,
    request_type: RequestType,
    candidates: Vec<Candidate>,
    backend: Option<String>,
    reason: String,
    started: Instant,
    prompt_tokens: u32,
    cost_per_1k_tokens: f64,
}

fn finalize(
    state: &AppState,
    ctx: DecisionContext,
    status: StatusCode,
    extra_reason: Option<String>,
    completion_tokens: u32,
    prompt_override: Option<u32>,
) -> RoutingDecision {
    let prompt_tokens = match prompt_override {
        Some(value) if value > 0 => value,
        _ => ctx.prompt_tokens,
    };
    let reason = match extra_reason {
        Some(extra) => format!("{}; {extra}", ctx.reason),
        None => ctx.reason.clone(),
    };
    let total_tokens = prompt_tokens + completion_tokens;
    let cost_usd =
        ((f64::from(total_tokens) / 1000.0) * ctx.cost_per_1k_tokens * 1e8).round() / 1e8;
    let decision = RoutingDecision {
        request_id: ctx.request_id,
        alias: ctx.alias,
        request_type: ctx.request_type.as_str().to_string(),
        candidates: ctx.candidates,
        backend: ctx.backend,
        reason,
        fallbacks_tried: Vec::new(),
        latency_ms: ctx.started.elapsed().as_millis() as u64,
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cost_usd,
        status: status.as_u16(),
    };
    state.decisions.record(decision.clone());
    println!("{}", decision.log_line());
    decision
}

/// Record and log a chat request that was rejected before any backend was called.
fn reject(
    state: &AppState,
    request_id: &str,
    started: Instant,
    body: &[u8],
    status: StatusCode,
    reason: String,
) -> Response {
    let alias = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("model")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string());
    let decision = RoutingDecision {
        request_id: request_id.to_string(),
        alias,
        request_type: "unknown".to_string(),
        candidates: Vec::new(),
        backend: None,
        reason: reason.clone(),
        fallbacks_tried: Vec::new(),
        latency_ms: started.elapsed().as_millis() as u64,
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
        status: status.as_u16(),
    };
    state.decisions.record(decision.clone());
    println!("{}", decision.log_line());
    api_error(status, &reason, error_code_for(status))
}

fn with_request_id(mut response: Response, request_id: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(request_id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}

async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request_id = state.next_request_id();
    let started = Instant::now();

    if let Err((status, message)) = check_api_key(&state, &headers) {
        return reject(&state, &request_id, started, &body, status, message);
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return reject(
                &state,
                &request_id,
                started,
                &body,
                StatusCode::BAD_REQUEST,
                format!("invalid JSON body: {err}"),
            );
        }
    };
    let Some(alias) = payload
        .get("model")
        .and_then(|m| m.as_str())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
    else {
        return reject(
            &state,
            &request_id,
            started,
            &body,
            StatusCode::BAD_REQUEST,
            "missing required string field `model`".to_string(),
        );
    };

    let stream_requested = payload
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);
    let request_type = router::classify_request(&payload, state.config.routing.long_context_tokens);
    let prompt_tokens = router::estimate_prompt_tokens(&payload);

    let outcome = match state.router.choose(&alias, request_type) {
        Ok(outcome) => outcome,
        Err(err) => {
            let status = err.status();
            let reason = err.message().to_string();
            return reject(&state, &request_id, started, &body, status, reason);
        }
    };

    let Some(backend) = state.backends.get(&outcome.chosen).cloned() else {
        return reject(
            &state,
            &request_id,
            started,
            &body,
            StatusCode::SERVICE_UNAVAILABLE,
            format!("backend `{}` is not configured", outcome.chosen),
        );
    };

    let ctx = DecisionContext {
        request_id: request_id.clone(),
        alias,
        request_type,
        candidates: outcome.candidates,
        backend: Some(outcome.chosen.clone()),
        reason: outcome.reason,
        started,
        prompt_tokens,
        cost_per_1k_tokens: backend.cost_per_1k_tokens,
    };

    let url = format!("{}/v1/chat/completions", backend.url.trim_end_matches('/'));
    let upstream = state
        .client
        .post(&url)
        .timeout(Duration::from_millis(
            state.config.timeouts.backend_timeout_ms,
        ))
        .header(CONTENT_TYPE, "application/json")
        .json(&payload)
        .send()
        .await;

    let response = match upstream {
        Ok(response) => response,
        Err(err) => {
            let timed_out = err.is_timeout();
            let status = if timed_out {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            };
            let detail = if timed_out {
                "upstream request timed out".to_string()
            } else {
                format!("upstream request failed: {}", err.without_url())
            };
            let decision = finalize(&state, ctx, status, Some(detail), 0, None);
            return with_request_id(
                api_error(status, &decision.reason, error_code_for(status)),
                &request_id,
            );
        }
    };

    let upstream_status = response.status();
    if !upstream_status.is_success() {
        let status =
            StatusCode::from_u16(upstream_status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let _ = response.bytes().await;
        let detail = format!("upstream returned status {}", upstream_status.as_u16());
        let decision = finalize(&state, ctx, status, Some(detail), 0, None);
        return with_request_id(
            api_error(status, &decision.reason, "upstream_error"),
            &request_id,
        );
    }

    if !stream_requested {
        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(err) => {
                let status = StatusCode::BAD_GATEWAY;
                let decision = finalize(
                    &state,
                    ctx,
                    status,
                    Some(format!("upstream body failed: {err}")),
                    0,
                    None,
                );
                return with_request_id(
                    api_error(status, &decision.reason, error_code_for(status)),
                    &request_id,
                );
            }
        };
        let parsed: Option<Value> = serde_json::from_slice(&bytes).ok();
        let usage_prompt = parsed
            .as_ref()
            .and_then(|v| v.pointer("/usage/prompt_tokens"))
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        let usage_completion = parsed
            .as_ref()
            .and_then(|v| v.pointer("/usage/completion_tokens"))
            .and_then(Value::as_u64)
            .map(|v| v as u32);
        let completion = usage_completion.unwrap_or_else(|| {
            parsed
                .as_ref()
                .map(router::estimate_completion_tokens)
                .unwrap_or(0)
        });
        finalize(&state, ctx, StatusCode::OK, None, completion, usage_prompt);
        let response = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        return with_request_id(response, &request_id);
    }

    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("text/event-stream"));
    let stream_state = StreamState {
        upstream: Box::pin(response.bytes_stream()),
        buf: Vec::new(),
        completion_tokens: 0,
        usage_completion: None,
        ctx: Some(ctx),
        state: state.clone(),
    };
    let body_stream = stream::unfold(stream_state, |mut st| async move {
        loop {
            match st.upstream.next().await {
                Some(Ok(chunk)) => {
                    consume_sse(
                        &mut st.buf,
                        &chunk,
                        &mut st.completion_tokens,
                        &mut st.usage_completion,
                    );
                    if chunk.is_empty() {
                        continue;
                    }
                    return Some((Ok::<Bytes, std::io::Error>(chunk), st));
                }
                Some(Err(err)) => {
                    if let Some(ctx) = st.ctx.take() {
                        finalize(
                            &st.state,
                            ctx,
                            StatusCode::OK,
                            Some(format!("upstream stream error: {err}")),
                            st.completion_tokens,
                            None,
                        );
                    }
                    return Some((
                        Err(std::io::Error::other(
                            "upstream stream closed with an error",
                        )),
                        st,
                    ));
                }
                None => {
                    if let Some(ctx) = st.ctx.take() {
                        let completion = st.usage_completion.unwrap_or(0).max(st.completion_tokens);
                        finalize(&st.state, ctx, StatusCode::OK, None, completion, None);
                    }
                    return None;
                }
            }
        }
    });

    let response = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    with_request_id(response, &request_id)
}

type UpstreamStream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

struct StreamState {
    upstream: UpstreamStream,
    buf: Vec<u8>,
    completion_tokens: u32,
    usage_completion: Option<u32>,
    ctx: Option<DecisionContext>,
    state: Arc<AppState>,
}

impl Drop for StreamState {
    /// Runs when the client closes the stream early. Records the decision once.
    fn drop(&mut self) {
        if let Some(ctx) = self.ctx.take() {
            let completion = self
                .usage_completion
                .unwrap_or(0)
                .max(self.completion_tokens);
            finalize(
                &self.state,
                ctx,
                StatusCode::OK,
                Some("stream ended before the upstream finished".to_string()),
                completion,
                None,
            );
        }
    }
}

/// Read SSE events from upstream bytes and count completion tokens:
/// one token per content or tool call delta. Usage chunks, when present, win.
fn consume_sse(
    buf: &mut Vec<u8>,
    chunk: &[u8],
    completion_tokens: &mut u32,
    usage_completion: &mut Option<u32>,
) {
    buf.extend_from_slice(chunk);
    while let Some((end, separator)) = find_event_boundary(buf) {
        let event: Vec<u8> = buf.drain(..end + separator).collect();
        let text = String::from_utf8_lossy(&event);
        for line in text.lines() {
            let Some(rest) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let rest = rest.trim();
            if rest.is_empty() || rest == "[DONE]" {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(rest) else {
                continue;
            };
            if let Some(n) = value
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64)
            {
                *usage_completion = Some(n as u32);
            }
            if let Some(choices) = value.get("choices").and_then(Value::as_array) {
                for choice in choices {
                    let Some(delta) = choice.get("delta") else {
                        continue;
                    };
                    let has_text = delta
                        .get("content")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty());
                    let has_tool = delta
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|calls| !calls.is_empty());
                    if has_text || has_tool {
                        *completion_tokens += 1;
                    }
                }
            }
        }
    }
}

fn find_event_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == b'\n' && i + 1 < buf.len() && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if buf[i] == b'\r'
            && i + 3 < buf.len()
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}
