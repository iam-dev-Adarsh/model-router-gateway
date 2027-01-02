use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router as AxumRouter};
use bytes::Bytes;
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{json, Value};

use crate::auth::{self, RuntimeAuth};
use crate::config::{BackendConfig, Config, RequestType};
use crate::decision::{
    log_event, now_epoch_ms, now_ms, AttemptRecord, Candidate, DecisionLog, RoutingDecision,
    SkippedEntry,
};
use crate::limits::{KeyLimits, LimitRejection, Limiter};
use crate::metrics::Metrics;
use crate::queue::{Permit, QueueError, Scheduler};
use crate::resilience::{self, Admission};
use crate::router::{self, RouteError, RouteOutcome, Router};
use crate::session::{
    clear_cookie, constant_time_eq, cookie_value, session_cookie, LoginLimiter, SessionSigner,
    ADMIN_COOKIE_NAME,
};
use crate::usage::UsageTracker;

const LANDING_HTML: &str = include_str!("../static/landing.html");
const ADMIN_HTML: &str = include_str!("../static/index.html");
const ADMIN_CSS: &str = include_str!("../static/style.css");
const ADMIN_JS: &str = include_str!("../static/app.js");

/// One generation of the config and everything built from it.
/// A request keeps the snapshot it started with, so a reload never changes
/// a request that is already in flight.
pub struct RuntimeConfig {
    pub generation: u64,
    pub config: Config,
    pub router: Router,
    pub backends: HashMap<String, BackendConfig>,
    pub backend_keys: HashMap<String, String>,
}

/// Shared gateway state. Everything lives in this process.
pub struct AppState {
    current: RwLock<Arc<RuntimeConfig>>,
    config_path: Option<PathBuf>,
    active_generation: Arc<AtomicU64>,
    pub decisions: DecisionLog,
    pub client: reqwest::Client,
    pub auth: RuntimeAuth,
    pub queue: Scheduler,
    pub limiter: Limiter,
    pub usage: UsageTracker,
    pub metrics: Metrics,
    pub login_limiter: LoginLimiter,
    pub session: SessionSigner,
    request_counter: AtomicU64,
    started: Instant,
}

impl AppState {
    pub fn new(config: Config, auth: RuntimeAuth) -> Result<Arc<AppState>, String> {
        AppState::build(config, auth, None)
    }

    /// Like `new`, and remembers the config file path so SIGHUP can reload it.
    pub fn new_with_config_path(
        config: Config,
        auth: RuntimeAuth,
        path: PathBuf,
    ) -> Result<Arc<AppState>, String> {
        AppState::build(config, auth, Some(path))
    }

    fn build(
        config: Config,
        auth: RuntimeAuth,
        config_path: Option<PathBuf>,
    ) -> Result<Arc<AppState>, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(config.timeouts.connect_timeout_ms))
            .build()
            .map_err(|e| format!("timeouts: cannot build the HTTP client: {e}"))?;
        let queue = Scheduler::new(config.limits.max_concurrent, config.limits.queue_size);
        let active_generation = Arc::new(AtomicU64::new(1));
        let runtime = Arc::new(Self::make_runtime(
            config,
            1,
            &client,
            &auth,
            &active_generation,
        ));
        Self::spawn_health(&runtime, &client, &active_generation);
        let session_secret = format!(
            "router-admin-session:{}:{}:{}",
            auth.admin_password.clone().unwrap_or_default(),
            now_ms(),
            std::process::id()
        );
        Ok(Arc::new(AppState {
            current: RwLock::new(runtime),
            config_path,
            active_generation,
            decisions: DecisionLog::new(),
            client,
            auth,
            queue,
            limiter: Limiter::new(),
            usage: UsageTracker::new(),
            metrics: Metrics::new(),
            login_limiter: LoginLimiter::new(),
            session: SessionSigner::new(&[&session_secret]),
            request_counter: AtomicU64::new(0),
            started: Instant::now(),
        }))
    }

    /// The config snapshot for one request or admin call.
    pub fn runtime(&self) -> Arc<RuntimeConfig> {
        self.current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn make_runtime(
        config: Config,
        generation: u64,
        _client: &reqwest::Client,
        auth: &RuntimeAuth,
        _active_generation: &Arc<AtomicU64>,
    ) -> RuntimeConfig {
        let router = Router::new(&config);
        let backends = config
            .backends
            .iter()
            .map(|b| (b.name.clone(), b.clone()))
            .collect();
        let mut backend_keys = auth::resolve_backend_keys(&config);
        for (name, value) in &auth.backend_keys {
            backend_keys.insert(name.clone(), value.clone());
        }
        RuntimeConfig {
            generation,
            config,
            router,
            backends,
            backend_keys,
        }
    }

    /// Start one health task per backend for this generation.
    fn spawn_health(
        runtime: &RuntimeConfig,
        client: &reqwest::Client,
        active_generation: &Arc<AtomicU64>,
    ) {
        let registry = runtime.router.registry().clone();
        for backend in &runtime.config.backends {
            let backend = backend.clone();
            let client = client.clone();
            let registry = registry.clone();
            let active_generation = active_generation.clone();
            let generation = runtime.generation;
            tokio::spawn(async move {
                crate::health::run(backend, client, registry, generation, active_generation).await;
            });
        }
    }

    /// Re-read the config file that the gateway started with. Same as the SIGHUP action.
    pub fn reload(&self) -> Result<u64, String> {
        let Some(path) = &self.config_path else {
            return Err("config reload is not enabled: no config path".to_string());
        };
        self.reload_from(path)
    }

    /// Read, validate and apply a config file. A bad file is rejected and the
    /// running config stays in place. One JSON log line is written either way.
    pub fn reload_from(&self, path: &Path) -> Result<u64, String> {
        let current_generation = self.runtime().generation;
        match Config::load(path) {
            Ok(config) => {
                let generation = current_generation + 1;
                let runtime = Arc::new(Self::make_runtime(
                    config,
                    generation,
                    &self.client,
                    &self.auth,
                    &self.active_generation,
                ));
                self.active_generation.store(generation, Ordering::SeqCst);
                *self
                    .current
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = runtime.clone();
                Self::spawn_health(&runtime, &self.client, &self.active_generation);
                log_event(
                    "config_reload",
                    json!({
                        "result": "applied",
                        "generation": generation,
                        "path": path.display().to_string(),
                        "backends": runtime.config.backends.len(),
                        "aliases": runtime.config.aliases.len(),
                        "routes": runtime.config.routes.len()
                    }),
                );
                Ok(generation)
            }
            Err(err) => {
                let reason = err.to_string();
                log_event(
                    "config_reload",
                    json!({
                        "result": "rejected",
                        "generation": current_generation,
                        "path": path.display().to_string(),
                        "reason": reason
                    }),
                );
                Err(reason)
            }
        }
    }

    fn next_request_id(&self) -> String {
        let n = self.request_counter.fetch_add(1, Ordering::Relaxed) + 1;
        format!("req-{:x}-{:04x}", now_ms(), n & 0xffff)
    }
}

pub fn build_app(state: Arc<AppState>) -> AxumRouter {
    AxumRouter::new()
        .route("/", get(landing_page))
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics_endpoint))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/admin", get(admin_index))
        .route("/admin/", get(admin_index))
        .route("/admin/style.css", get(admin_css))
        .route("/admin/app.js", get(admin_js))
        .route("/admin/api/login", post(admin_login))
        .route("/admin/api/logout", post(admin_logout))
        .route("/admin/api/status", get(admin_status))
        .with_state(state)
}

/// Bind and serve the gateway.
pub async fn run(state: Arc<AppState>, addr: SocketAddr) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        build_app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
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
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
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

/// Returns the key name for a valid API key.
fn check_api_key(state: &AppState, headers: &HeaderMap) -> Result<String, (StatusCode, String)> {
    let Some(token) = bearer_token(headers) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            "missing Authorization: Bearer <api key> header".to_string(),
        ));
    };
    match state.auth.find_key(token) {
        Some(key) => Ok(key.name.clone()),
        None => Err((StatusCode::UNAUTHORIZED, "unknown API key".to_string())),
    }
}

fn plain_response(status: StatusCode, message: &str) -> Response {
    let mut response = (status, message.to_string()).into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// Why the admin area is off, if the admin password environment variable is missing.
fn admin_guard(state: &AppState, runtime: &RuntimeConfig) -> Result<(), Response> {
    match state
        .auth
        .admin_disabled_reason(&runtime.config.server.admin_password_env)
    {
        Some(reason) => Err(plain_response(StatusCode::SERVICE_UNAVAILABLE, &reason)),
        None => Ok(()),
    }
}

/// Admin API calls need a valid signed session cookie.
fn check_admin_session(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let now_s = now_epoch_ms() / 1000;
    let ok = cookie_value(headers, ADMIN_COOKIE_NAME)
        .is_some_and(|value| state.session.verify_at(value, now_s));
    if ok {
        Ok(())
    } else {
        Err(api_error(
            StatusCode::UNAUTHORIZED,
            "admin login required",
            "unauthorized",
        ))
    }
}

async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok", "service": "model-router-gateway"}))
}

async fn metrics_endpoint(State(state): State<Arc<AppState>>) -> Response {
    let runtime = state.runtime();
    let backends = runtime.router.registry().snapshots(Instant::now());
    let queue = state.queue.snapshot();
    let body = state.metrics.render(&backends, &queue);
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn list_models(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err((status, message)) = check_api_key(&state, &headers) {
        return api_error(status, &message, error_code_for(status));
    }
    let runtime = state.runtime();
    let data: Vec<Value> = runtime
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

/// Public landing page at the root path. Same page for every visitor.
async fn landing_page() -> Response {
    Html(LANDING_HTML).into_response()
}

async fn admin_index(State(state): State<Arc<AppState>>) -> Response {
    let runtime = state.runtime();
    if let Err(response) = admin_guard(&state, &runtime) {
        return response;
    }
    Html(ADMIN_HTML).into_response()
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

/// Check credentials and start a signed admin session.
/// At most 5 tries per IP in one minute; the next try gets 429 with Retry-After.
async fn admin_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let runtime = state.runtime();
    if let Err(response) = admin_guard(&state, &runtime) {
        return response;
    }
    let now_ms = now_epoch_ms();
    let ip = peer.ip().to_string();
    if let Err(retry_after_s) = state.login_limiter.try_acquire(&ip, now_ms) {
        let payload = json!({
            "error": {
                "message": format!("too many login tries from {ip}; retry after {retry_after_s} s"),
                "type": "rate_limit_error",
                "code": "too_many_attempts",
                "retry_after": retry_after_s
            }
        });
        let mut response = (StatusCode::TOO_MANY_REQUESTS, Json(payload)).into_response();
        let _ = response.headers_mut().insert(
            RETRY_AFTER,
            HeaderValue::from_str(&retry_after_s.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("1")),
        );
        return response;
    }
    let user = body["user"].as_str().unwrap_or("");
    let password = body["password"].as_str().unwrap_or("");
    let expected_user = runtime.config.server.admin_user.as_str();
    let expected_password = state.auth.admin_password.as_deref().unwrap_or("");
    let ok = constant_time_eq(user.as_bytes(), expected_user.as_bytes())
        && constant_time_eq(password.as_bytes(), expected_password.as_bytes());
    if !ok {
        return api_error(
            StatusCode::UNAUTHORIZED,
            "wrong user or password",
            "invalid_credentials",
        );
    }
    let value = state.session.sign_at(now_ms / 1000);
    let cookie = session_cookie(&value, state.session.ttl_s());
    let mut response =
        Json(json!({"ok": true, "expires_in_s": state.session.ttl_s()})).into_response();
    if let Ok(header) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(SET_COOKIE, header);
    }
    response
}

async fn admin_logout() -> Response {
    let mut response = Json(json!({"ok": true})).into_response();
    if let Ok(header) = HeaderValue::from_str(&clear_cookie()) {
        response.headers_mut().insert(SET_COOKIE, header);
    }
    response
}

/// Last minute traffic per backend: requests, errors, error rate, traffic share and average latency.
fn backend_window_stats(decisions: &[RoutingDecision], names: &[String], now_ms: u64) -> Value {
    let window_ms = 60_000u64;
    let mut stats: HashMap<&str, (u64, u64, u64, u64, u64)> = HashMap::new();
    let mut total_ok = 0u64;
    let mut in_window = 0u64;
    for decision in decisions {
        if now_ms.saturating_sub(decision.ts_ms) > window_ms {
            continue;
        }
        in_window += 1;
        for attempt in &decision.attempts {
            let entry = stats.entry(attempt.backend.as_str()).or_default();
            entry.0 += 1;
            if attempt.outcome != "success" {
                entry.1 += 1;
            }
            entry.3 += attempt.latency_ms;
            entry.4 += 1;
        }
        if decision.status == 200
            && !decision.partial
            && decision
                .backend
                .as_deref()
                .is_some_and(|backend| decision.attempts.iter().any(|a| a.backend == backend))
        {
            if let Some(backend) = decision.backend.as_deref() {
                stats.entry(backend).or_default().2 += 1;
                total_ok += 1;
            }
        }
    }
    let per_backend: Vec<Value> = names
        .iter()
        .map(|name| {
            let (requests, errors, ok, latency_sum, latency_n) =
                stats.get(name.as_str()).copied().unwrap_or((0, 0, 0, 0, 0));
            json!({
                "name": name,
                "requests_per_minute": requests,
                "errors": errors,
                "error_rate": if requests > 0 { errors as f64 / requests as f64 } else { 0.0 },
                "traffic_share": if total_ok > 0 { ok as f64 / total_ok as f64 } else { 0.0 },
                "avg_latency_ms": latency_sum.checked_div(latency_n).unwrap_or(0)
            })
        })
        .collect();
    json!({
        "window_s": 60,
        "requests_in_window": in_window,
        "backends": per_backend
    })
}

async fn admin_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let runtime = state.runtime();
    if let Err(response) = admin_guard(&state, &runtime) {
        return response;
    }
    if let Err(response) = check_admin_session(&state, &headers) {
        return response;
    }
    let config = &runtime.config;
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
    let now = Instant::now();
    let now_ms = now_epoch_ms();
    let backends = runtime.router.registry().snapshots(now);
    let backend_names: Vec<String> = config.backends.iter().map(|b| b.name.clone()).collect();
    let decisions = state.decisions.recent();
    let stats = backend_window_stats(&decisions, &backend_names, now_ms);
    let limits = state.limiter.snapshot(now_ms, &config.rate_limits);
    let usage = state.usage.snapshot();
    Json(json!({
        "gateway": "model-router-gateway",
        "config_generation": runtime.generation,
        "uptime_s": state.started.elapsed().as_secs(),
        "aliases": aliases,
        "routes": routes,
        "backends": backends,
        "stats": stats,
        "limits": limits,
        "usage": usage,
        "queue": state.queue.snapshot(),
        "decisions": decisions
    }))
    .into_response()
}

/// Context kept while one chat request is routed and proxied.
#[derive(Clone)]
struct DecisionContext {
    ts_ms: u64,
    request_id: String,
    key: String,
    alias: String,
    request_type: RequestType,
    candidates: Vec<Candidate>,
    skipped: Vec<SkippedEntry>,
    attempts: Vec<AttemptRecord>,
    backend: Option<String>,
    reason: String,
    started: Instant,
    wait_ms: u64,
    prompt_tokens: u32,
    cost_per_1k_tokens: f64,
}

/// Store the decision, write the log line and move the metrics, usage and limit counters.
fn emit_decision(state: &AppState, decision: RoutingDecision) -> RoutingDecision {
    state.metrics.observe_request(&decision);
    if decision.status == 200 && !decision.rate_limited {
        if let Some(backend) = &decision.backend {
            state.usage.record(
                decision.ts_ms,
                &decision.key,
                backend,
                decision.prompt_tokens,
                decision.completion_tokens,
                decision.cost_usd,
            );
            state.limiter.record_tokens(
                &decision.key,
                u64::from(decision.total_tokens),
                decision.ts_ms,
            );
            state.metrics.observe_tokens_cost(
                &decision.key,
                backend,
                decision.prompt_tokens,
                decision.completion_tokens,
                decision.cost_usd,
            );
        }
    }
    state.decisions.record(decision.clone());
    println!("{}", decision.log_line());
    decision
}

/// Build the routing decision, store it and write the JSON log line.
#[allow(clippy::too_many_arguments)]
fn finalize(
    state: &AppState,
    ctx: DecisionContext,
    status: StatusCode,
    extra_reason: Option<String>,
    completion_tokens: u32,
    prompt_override: Option<u32>,
    final_attempt: Option<AttemptRecord>,
    partial: bool,
) -> RoutingDecision {
    let prompt_tokens = match prompt_override {
        Some(value) if value > 0 => value,
        _ => ctx.prompt_tokens,
    };
    let total_tokens = prompt_tokens + completion_tokens;
    let cost_usd =
        ((f64::from(total_tokens) / 1000.0) * ctx.cost_per_1k_tokens * 1e8).round() / 1e8;
    let mut attempts = ctx.attempts;
    if let Some(attempt) = final_attempt {
        attempts.push(attempt);
    }
    let fallbacks_tried: Vec<String> = attempts
        .iter()
        .take(attempts.len().saturating_sub(1))
        .filter(|a| a.outcome == "failed")
        .map(|a| a.backend.clone())
        .collect();
    let retries = fallbacks_tried.len() as u32;
    let reason = match extra_reason {
        Some(extra) => format!("{}; {extra}", ctx.reason),
        None => ctx.reason.clone(),
    };
    let decision = RoutingDecision {
        ts_ms: ctx.ts_ms,
        request_id: ctx.request_id,
        key: ctx.key,
        alias: ctx.alias,
        request_type: ctx.request_type.as_str().to_string(),
        candidates: ctx.candidates,
        skipped: ctx.skipped,
        attempts,
        backend: ctx.backend,
        reason,
        fallbacks_tried,
        retries,
        latency_ms: ctx.started.elapsed().as_millis() as u64,
        wait_ms: ctx.wait_ms,
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cost_usd,
        status: status.as_u16(),
        partial,
        rate_limited: false,
    };
    emit_decision(state, decision)
}

fn alias_from_body(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("model")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// Record and log a chat request that was rejected before any backend was called.
#[allow(clippy::too_many_arguments)]
fn reject(
    state: &AppState,
    request_id: &str,
    started: Instant,
    body: &[u8],
    key: &str,
    status: StatusCode,
    reason: String,
    code: &str,
    retry_after_s: Option<u64>,
    wait_ms: u64,
    rate_limited: bool,
    extra: Option<(&str, Vec<AttemptRecord>, Vec<SkippedEntry>)>,
) -> Response {
    let (request_type, attempts, skipped, backend) = match extra {
        Some((request_type, attempts, skipped)) => {
            let backend = attempts.last().map(|a| a.backend.clone());
            (request_type.to_string(), attempts, skipped, backend)
        }
        None => ("unknown".to_string(), Vec::new(), Vec::new(), None),
    };
    let ts_ms = now_epoch_ms().saturating_sub(started.elapsed().as_millis() as u64);
    let decision = RoutingDecision {
        ts_ms,
        request_id: request_id.to_string(),
        key: key.to_string(),
        alias: alias_from_body(body),
        request_type,
        candidates: Vec::new(),
        skipped,
        attempts,
        backend,
        reason: reason.clone(),
        fallbacks_tried: Vec::new(),
        retries: 0,
        latency_ms: started.elapsed().as_millis() as u64,
        wait_ms,
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
        status: status.as_u16(),
        partial: false,
        rate_limited,
    };
    emit_decision(state, decision);
    let mut response = api_error(status, &reason, code);
    if let Some(seconds) = retry_after_s {
        let _ = response.headers_mut().insert(
            RETRY_AFTER,
            HeaderValue::from_str(&seconds.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("1")),
        );
    }
    response
}

/// 429 response for a key over its limit. Names the key, the limit and the reset time.
#[allow(clippy::too_many_arguments)]
fn rate_limit_reject(
    state: &AppState,
    request_id: &str,
    started: Instant,
    alias: &str,
    key: &str,
    request_type: RequestType,
    rejection: &LimitRejection,
) -> Response {
    state.metrics.inc_rate_limited(key, rejection.kind.as_str());
    let reason = rejection.message(key);
    let ts_ms = now_epoch_ms().saturating_sub(started.elapsed().as_millis() as u64);
    let decision = RoutingDecision {
        ts_ms,
        request_id: request_id.to_string(),
        key: key.to_string(),
        alias: alias.to_string(),
        request_type: request_type.as_str().to_string(),
        candidates: Vec::new(),
        skipped: Vec::new(),
        attempts: Vec::new(),
        backend: None,
        reason: reason.clone(),
        fallbacks_tried: Vec::new(),
        retries: 0,
        latency_ms: started.elapsed().as_millis() as u64,
        wait_ms: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
        status: StatusCode::TOO_MANY_REQUESTS.as_u16(),
        partial: false,
        rate_limited: true,
    };
    emit_decision(state, decision);
    let payload = json!({
        "error": {
            "message": reason,
            "type": "rate_limit_error",
            "code": "rate_limited",
            "key": key,
            "limit": rejection.kind.as_str(),
            "limit_value": rejection.limit,
            "used": rejection.used,
            "window": rejection.kind.window(),
            "reset_at_ms": rejection.reset_at_ms,
            "retry_after": rejection.retry_after_s
        }
    });
    let mut response = (StatusCode::TOO_MANY_REQUESTS, Json(payload)).into_response();
    let _ = response.headers_mut().insert(
        RETRY_AFTER,
        HeaderValue::from_str(&rejection.retry_after_s.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("1")),
    );
    response
}

/// Use the client X-Request-Id when it is short and safe, else make a new id.
fn request_id_from_headers(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-request-id")?.to_str().ok()?.trim();
    if raw.is_empty() || raw.len() > 64 {
        return None;
    }
    if !raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return None;
    }
    Some(raw.to_string())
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
    let request_id = request_id_from_headers(&headers).unwrap_or_else(|| state.next_request_id());
    let started = Instant::now();
    let runtime = state.runtime();

    let key_name = match check_api_key(&state, &headers) {
        Ok(name) => name,
        Err((status, message)) => {
            return with_request_id(
                reject(
                    &state,
                    &request_id,
                    started,
                    &body,
                    "unknown",
                    status,
                    message,
                    error_code_for(status),
                    None,
                    0,
                    false,
                    None,
                ),
                &request_id,
            );
        }
    };
    let priority = runtime
        .config
        .auth
        .key_priorities
        .get(&key_name)
        .copied()
        .unwrap_or(runtime.config.limits.default_priority);

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return with_request_id(
                reject(
                    &state,
                    &request_id,
                    started,
                    &body,
                    &key_name,
                    StatusCode::BAD_REQUEST,
                    format!("invalid JSON body: {err}"),
                    "invalid_request",
                    None,
                    0,
                    false,
                    None,
                ),
                &request_id,
            );
        }
    };
    let Some(alias) = payload
        .get("model")
        .and_then(|m| m.as_str())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
    else {
        return with_request_id(
            reject(
                &state,
                &request_id,
                started,
                &body,
                &key_name,
                StatusCode::BAD_REQUEST,
                "missing required string field `model`".to_string(),
                "invalid_request",
                None,
                0,
                false,
                None,
            ),
            &request_id,
        );
    };

    let stream_requested = payload
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);
    let request_type =
        router::classify_request(&payload, runtime.config.routing.long_context_tokens);
    let prompt_tokens = router::estimate_prompt_tokens(&payload);

    // Per key limits are checked before any backend is picked.
    let limits = KeyLimits::for_key(&runtime.config.rate_limits, &key_name);
    if let Err(rejection) = state.limiter.check(&key_name, &limits, now_epoch_ms()) {
        return with_request_id(
            rate_limit_reject(
                &state,
                &request_id,
                started,
                &alias,
                &key_name,
                request_type,
                &rejection,
            ),
            &request_id,
        );
    }

    let outcome = match runtime.router.choose(&alias, request_type) {
        Ok(outcome) => outcome,
        Err(err) => {
            let status = err.status();
            let code = match err {
                RouteError::UnknownModel(_) => "model_not_found",
                RouteError::NoCandidate { .. } => "no_backend",
            };
            let skipped = err.skipped().to_vec();
            let extra = Some((request_type.as_str(), Vec::new(), skipped));
            return with_request_id(
                reject(
                    &state,
                    &request_id,
                    started,
                    &body,
                    &key_name,
                    status,
                    err.message().to_string(),
                    code,
                    None,
                    0,
                    false,
                    extra,
                ),
                &request_id,
            );
        }
    };

    // Queue for a concurrency slot. Higher priority keys go first.
    let permit = match state
        .queue
        .acquire(
            priority,
            Duration::from_millis(runtime.config.limits.queue_timeout_ms),
        )
        .await
    {
        Ok(permit) => permit,
        Err(err) => {
            let retry_after = 1 + runtime.config.limits.queue_timeout_ms / 1000;
            let (message, code, wait_ms) = match err {
                QueueError::Full { waiting, size } => (
                    format!(
                        "request queue is full ({waiting} waiting, size {size}); retry after {retry_after} s"
                    ),
                    "queue_full",
                    0,
                ),
                QueueError::Timeout { waited_ms } => (
                    format!(
                        "request waited {waited_ms} ms for a free slot and gave up; retry after {retry_after} s"
                    ),
                    "queue_timeout",
                    waited_ms,
                ),
            };
            return with_request_id(
                reject(
                    &state,
                    &request_id,
                    started,
                    &body,
                    &key_name,
                    StatusCode::SERVICE_UNAVAILABLE,
                    message,
                    code,
                    Some(retry_after),
                    wait_ms,
                    false,
                    Some((request_type.as_str(), Vec::new(), Vec::new())),
                ),
                &request_id,
            );
        }
    };

    let ts_ms = now_epoch_ms().saturating_sub(started.elapsed().as_millis() as u64);
    let ctx = DecisionContext {
        ts_ms,
        request_id: request_id.clone(),
        key: key_name,
        alias: alias.clone(),
        request_type,
        candidates: outcome.candidates.clone(),
        skipped: outcome.skipped.clone(),
        attempts: Vec::new(),
        backend: None,
        reason: outcome.reason.clone(),
        started,
        wait_ms: permit.waited_ms(),
        prompt_tokens,
        cost_per_1k_tokens: 0.0,
    };

    execute_with_fallback(
        state,
        runtime,
        ctx,
        permit,
        outcome,
        &payload,
        stream_requested,
        &request_id,
    )
    .await
}

/// Try the chosen backend, then fall back along the plan with retries and backoff.
/// Retries happen only before any byte of the response has been sent to the client.
#[allow(clippy::too_many_arguments)]
async fn execute_with_fallback(
    state: Arc<AppState>,
    runtime: Arc<RuntimeConfig>,
    mut ctx: DecisionContext,
    permit: Permit,
    outcome: RouteOutcome,
    payload: &Value,
    stream_requested: bool,
    request_id: &str,
) -> Response {
    let max_attempts = runtime.config.retry.max_attempts.max(1);
    let base_backoff = runtime.config.retry.base_backoff_ms;
    let max_backoff = runtime.config.retry.max_backoff_ms;
    let mut plan_iter = outcome.plan.iter().peekable();
    let mut attempts: Vec<AttemptRecord> = Vec::new();
    let mut http_attempts: u32 = 0;
    let mut last_failure: Option<(StatusCode, String, String)> = None;
    let alias = ctx.alias.clone();

    while let Some(candidate) = plan_iter.next() {
        if http_attempts >= max_attempts {
            break;
        }
        let Some(backend) = runtime.backends.get(candidate).cloned() else {
            ctx.skipped.push(SkippedEntry {
                backend: candidate.clone(),
                reason: "backend is not configured".to_string(),
            });
            continue;
        };
        let probe = match runtime
            .router
            .registry()
            .get(candidate)
            .map(|runtime| runtime.begin_attempt(Instant::now()))
        {
            Some(Admission::Allowed { probe }) => probe,
            Some(Admission::Skip(reason)) => {
                ctx.skipped.push(SkippedEntry {
                    backend: candidate.clone(),
                    reason,
                });
                continue;
            }
            None => continue,
        };

        http_attempts += 1;
        ctx.backend = Some(candidate.clone());
        ctx.cost_per_1k_tokens = backend.cost_per_1k_tokens;
        let attempt_started = Instant::now();
        let url = format!("{}/v1/chat/completions", backend.url.trim_end_matches('/'));
        let mut request = state
            .client
            .post(&url)
            .timeout(Duration::from_millis(
                runtime.config.timeouts.backend_timeout_ms,
            ))
            .header(CONTENT_TYPE, "application/json");
        if let Some(backend_key) = runtime.backend_keys.get(candidate) {
            request = request.bearer_auth(backend_key);
        }
        let upstream = request.json(payload).send().await;

        let failure: Option<(StatusCode, String)> = match upstream {
            Err(err) => {
                let timed_out = err.is_timeout();
                let status = if timed_out {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::BAD_GATEWAY
                };
                let reason = if timed_out {
                    "request timed out".to_string()
                } else {
                    format!("request failed: {}", err.without_url())
                };
                record_attempt_failure(&runtime, candidate, probe);
                Some((status, reason))
            }
            Ok(response) => {
                let upstream_status = response.status();
                if !upstream_status.is_success() {
                    let status = StatusCode::from_u16(upstream_status.as_u16())
                        .unwrap_or(StatusCode::BAD_GATEWAY);
                    let _ = response.bytes().await;
                    let reason = format!("upstream returned status {}", upstream_status.as_u16());
                    let retryable =
                        upstream_status.is_server_error() || upstream_status.as_u16() == 429;
                    if !retryable {
                        record_attempt_success(&runtime, candidate, probe, attempt_started);
                        let latency = attempt_started.elapsed().as_millis() as u64;
                        attempts.push(AttemptRecord {
                            backend: candidate.clone(),
                            outcome: "failed".to_string(),
                            reason: reason.clone(),
                            latency_ms: latency,
                            probe,
                        });
                        ctx.attempts = attempts;
                        finalize(
                            &state,
                            ctx,
                            status,
                            Some(format!("backend `{candidate}` answered with `{reason}`")),
                            0,
                            None,
                            None,
                            false,
                        );
                        drop(permit);
                        return with_request_id(
                            api_error(
                                status,
                                &format!("backend `{candidate}` answered: {reason}"),
                                "upstream_error",
                            ),
                            request_id,
                        );
                    }
                    record_attempt_failure(&runtime, candidate, probe);
                    Some((StatusCode::BAD_GATEWAY, reason))
                } else if !stream_requested {
                    // Read the whole body before replying so a body failure can still retry.
                    match response.bytes().await {
                        Err(err) => {
                            let reason = format!("response body failed: {err}");
                            record_attempt_failure(&runtime, candidate, probe);
                            Some((StatusCode::BAD_GATEWAY, reason))
                        }
                        Ok(bytes) => {
                            let latency = attempt_started.elapsed().as_millis() as u64;
                            record_attempt_success(&runtime, candidate, probe, attempt_started);
                            attempts.push(AttemptRecord {
                                backend: candidate.clone(),
                                outcome: "success".to_string(),
                                reason: "ok".to_string(),
                                latency_ms: latency,
                                probe,
                            });
                            ctx.attempts = attempts;
                            ctx.backend = Some(candidate.clone());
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
                            finalize(
                                &state,
                                ctx,
                                StatusCode::OK,
                                None,
                                completion,
                                usage_prompt,
                                None,
                                false,
                            );
                            drop(permit);
                            let response = Response::builder()
                                .status(StatusCode::OK)
                                .header(CONTENT_TYPE, "application/json")
                                .body(Body::from(bytes))
                                .unwrap_or_else(|_| {
                                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                                });
                            return with_request_id(response, request_id);
                        }
                    }
                } else {
                    // Streaming starts here. After the first byte, no retry is allowed.
                    record_attempt_success(&runtime, candidate, probe, attempt_started);
                    ctx.attempts = attempts;
                    ctx.backend = Some(candidate.clone());
                    let content_type = response
                        .headers()
                        .get(CONTENT_TYPE)
                        .cloned()
                        .unwrap_or_else(|| HeaderValue::from_static("text/event-stream"));
                    return start_stream(
                        state,
                        ctx,
                        permit,
                        candidate.clone(),
                        probe,
                        attempt_started,
                        http_attempts,
                        max_attempts,
                        response,
                        content_type,
                        request_id,
                    );
                }
            }
        };

        if let Some((status, reason)) = failure {
            attempts.push(AttemptRecord {
                backend: candidate.clone(),
                outcome: "failed".to_string(),
                reason: reason.clone(),
                latency_ms: attempt_started.elapsed().as_millis() as u64,
                probe,
            });
            last_failure = Some((status, candidate.clone(), reason));
            let has_next = plan_iter.peek().is_some();
            // Safe to retry: no byte has been sent to the client yet.
            if resilience::should_retry(false, http_attempts, max_attempts, has_next) {
                let delay = resilience::backoff_delay_ms(http_attempts, base_backoff, max_backoff);
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                continue;
            }
            break;
        }
    }

    // Every attempt failed.
    let (status, _, reason) = last_failure.unwrap_or((
        StatusCode::BAD_GATEWAY,
        "none".to_string(),
        "no backend attempt was made".to_string(),
    ));
    ctx.attempts = attempts;
    let tried = ctx
        .attempts
        .iter()
        .map(|a| format!("{}: {}", a.backend, a.reason))
        .collect::<Vec<_>>()
        .join("; ");
    let message = if tried.is_empty() {
        format!("no backend could be tried for alias `{alias}`: {reason}")
    } else {
        format!("all backends failed for alias `{alias}`: {tried}")
    };
    finalize(
        &state,
        ctx,
        status,
        Some(format!("all attempts failed ({tried})")),
        0,
        None,
        None,
        false,
    );
    drop(permit);
    with_request_id(api_error(status, &message, "backend_failed"), request_id)
}

fn record_attempt_failure(runtime: &RuntimeConfig, backend: &str, probe: bool) {
    if let Some(backend_runtime) = runtime.router.registry().get(backend) {
        backend_runtime.record_request_failure(Instant::now(), probe);
    }
}

fn record_attempt_success(
    runtime: &RuntimeConfig,
    backend: &str,
    probe: bool,
    attempt_started: Instant,
) {
    let latency = attempt_started.elapsed().as_millis() as u64;
    if let Some(backend_runtime) = runtime.router.registry().get(backend) {
        backend_runtime.record_request_success(probe, latency);
    }
}

#[allow(clippy::too_many_arguments)]
fn start_stream(
    state: Arc<AppState>,
    ctx: DecisionContext,
    permit: Permit,
    backend: String,
    probe: bool,
    attempt_started: Instant,
    http_attempts: u32,
    max_attempts: u32,
    response: reqwest::Response,
    content_type: HeaderValue,
    request_id: &str,
) -> Response {
    let stream_state = StreamState {
        upstream: Box::pin(response.bytes_stream()),
        buf: Vec::new(),
        completion_tokens: 0,
        usage_completion: None,
        ctx: Some(ctx),
        state: state.clone(),
        backend,
        probe,
        attempt_started,
        http_attempts,
        max_attempts,
        has_next: false,
        finished: false,
        _permit: permit,
    };
    let body_stream = stream::unfold(stream_state, |mut st| async move {
        loop {
            if st.finished {
                return None;
            }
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
                    st.finished = true;
                    let reason = format!(
                        "backend `{}` stream failed after the first byte: {err}",
                        st.backend
                    );
                    let retry_safe = resilience::should_retry(
                        true,
                        st.http_attempts,
                        st.max_attempts,
                        st.has_next,
                    );
                    let outcome = if retry_safe { "failed" } else { "partial" };
                    if let Some(ctx) = st.ctx.take() {
                        let completion = st.usage_completion.unwrap_or(0).max(st.completion_tokens);
                        let attempt = AttemptRecord {
                            backend: st.backend.clone(),
                            outcome: outcome.to_string(),
                            reason: reason.clone(),
                            latency_ms: st.attempt_started.elapsed().as_millis() as u64,
                            probe: st.probe,
                        };
                        finalize(
                            &st.state,
                            ctx,
                            StatusCode::OK,
                            Some(reason.clone()),
                            completion,
                            None,
                            Some(attempt),
                            true,
                        );
                    }
                    let event = format!(
                        "data: {}\n\n",
                        json!({
                            "error": {
                                "message": reason,
                                "type": "upstream_error",
                                "code": "partial_failure"
                            }
                        })
                    );
                    return Some((Ok::<Bytes, std::io::Error>(Bytes::from(event)), st));
                }
                None => {
                    st.finished = true;
                    if let Some(ctx) = st.ctx.take() {
                        let completion = st.usage_completion.unwrap_or(0).max(st.completion_tokens);
                        let attempt = AttemptRecord {
                            backend: st.backend.clone(),
                            outcome: "success".to_string(),
                            reason: "ok".to_string(),
                            latency_ms: st.attempt_started.elapsed().as_millis() as u64,
                            probe: st.probe,
                        };
                        finalize(
                            &st.state,
                            ctx,
                            StatusCode::OK,
                            None,
                            completion,
                            None,
                            Some(attempt),
                            false,
                        );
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
    with_request_id(response, request_id)
}

type UpstreamStream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

struct StreamState {
    upstream: UpstreamStream,
    buf: Vec<u8>,
    completion_tokens: u32,
    usage_completion: Option<u32>,
    ctx: Option<DecisionContext>,
    state: Arc<AppState>,
    backend: String,
    probe: bool,
    attempt_started: Instant,
    http_attempts: u32,
    max_attempts: u32,
    has_next: bool,
    finished: bool,
    _permit: Permit,
}

impl Drop for StreamState {
    /// Runs when the client closes the stream early. Records the decision once.
    fn drop(&mut self) {
        if let Some(ctx) = self.ctx.take() {
            let completion = self
                .usage_completion
                .unwrap_or(0)
                .max(self.completion_tokens);
            let reason = "stream ended before the upstream finished".to_string();
            let attempt = AttemptRecord {
                backend: self.backend.clone(),
                outcome: "partial".to_string(),
                reason: reason.clone(),
                latency_ms: self.attempt_started.elapsed().as_millis() as u64,
                probe: self.probe,
            };
            finalize(
                &self.state,
                ctx,
                StatusCode::OK,
                Some(reason),
                completion,
                None,
                Some(attempt),
                true,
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
