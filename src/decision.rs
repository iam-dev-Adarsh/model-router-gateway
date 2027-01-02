use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Map, Value};

/// Number of recent decisions kept in process memory for the admin page.
pub const DECISION_LOG_CAPACITY: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub backend: String,
    pub weight: u32,
}

/// A backend that was not tried, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedEntry {
    pub backend: String,
    pub reason: String,
}

/// One attempt to call a backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttemptRecord {
    pub backend: String,
    /// `success`, `failed` or `partial` (stream broke after the first byte).
    pub outcome: String,
    pub reason: String,
    pub latency_ms: u64,
    /// True when this attempt was the half-open probe for the breaker.
    pub probe: bool,
}

/// Routing decision record for one request.
#[derive(Debug, Clone, Serialize)]
pub struct RoutingDecision {
    /// Time the request started, in epoch milliseconds.
    pub ts_ms: u64,
    pub request_id: String,
    /// Name of the API key that sent the request.
    pub key: String,
    pub alias: String,
    pub request_type: String,
    pub candidates: Vec<Candidate>,
    pub skipped: Vec<SkippedEntry>,
    pub attempts: Vec<AttemptRecord>,
    pub backend: Option<String>,
    pub reason: String,
    pub fallbacks_tried: Vec<String>,
    pub retries: u32,
    pub latency_ms: u64,
    pub wait_ms: u64,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
    pub cost_usd: f64,
    pub status: u16,
    pub partial: bool,
    /// True when the request was rejected because the key was over a limit.
    pub rate_limited: bool,
}

impl RoutingDecision {
    /// One structured JSON log line for this request.
    pub fn log_line(&self) -> String {
        json_line(
            "request",
            json!({
                "request_id": self.request_id,
                "key": self.key,
                "route": self.alias,
                "alias": self.alias,
                "request_type": self.request_type,
                "backend": self.backend,
                "reason": self.reason,
                "status": self.status,
                "latency_ms": self.latency_ms,
                "wait_ms": self.wait_ms,
                "retries": self.retries,
                "partial": self.partial,
                "rate_limited": self.rate_limited,
                "tokens": self.total_tokens,
                "prompt_tokens": self.prompt_tokens,
                "completion_tokens": self.completion_tokens,
                "cost_usd": self.cost_usd,
                "skipped": self.skipped,
                "attempts": self.attempts,
                "fallbacks_tried": self.fallbacks_tried,
            }),
        )
    }
}

/// Build one JSON log line with `ts_ms` and `event` plus the given fields.
fn json_line(event: &str, fields: Value) -> String {
    let mut map = Map::new();
    map.insert("ts_ms".to_string(), Value::from(now_epoch_ms()));
    map.insert("event".to_string(), Value::from(event));
    if let Value::Object(extra) = fields {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    Value::Object(map).to_string()
}

/// Write one structured JSON log line to stdout.
/// Used for config reloads, breaker state changes and request lines.
pub fn log_event(event: &str, fields: Value) {
    println!("{}", json_line(event, fields));
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

/// Epoch milliseconds as u64. Used for decision timestamps, limit windows and usage days.
pub fn now_epoch_ms() -> u64 {
    now_ms().min(u128::from(u64::MAX)) as u64
}

/// Bounded in-process list of the most recent routing decisions.
#[derive(Default)]
pub struct DecisionLog {
    inner: Mutex<VecDeque<RoutingDecision>>,
}

impl DecisionLog {
    pub fn new() -> Self {
        DecisionLog::default()
    }

    pub fn record(&self, decision: RoutingDecision) {
        let mut queue = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.len() == DECISION_LOG_CAPACITY {
            queue.pop_front();
        }
        queue.push_back(decision);
    }

    /// Decisions from oldest to newest.
    pub fn recent(&self) -> Vec<RoutingDecision> {
        let queue = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.iter().cloned().collect()
    }
}
