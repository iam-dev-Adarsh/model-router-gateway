use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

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
    pub request_id: String,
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
}

#[derive(Serialize)]
struct LogLine<'a> {
    ts_ms: u128,
    event: &'static str,
    request_id: &'a str,
    alias: &'a str,
    backend: Option<&'a str>,
    reason: &'a str,
    status: u16,
    ms: u64,
    wait_ms: u64,
    retries: u32,
    partial: bool,
    tokens: u32,
    prompt_tokens: u32,
    completion_tokens: u32,
    cost_usd: f64,
    skipped: &'a [SkippedEntry],
    attempts: &'a [AttemptRecord],
    fallbacks_tried: &'a [String],
}

impl RoutingDecision {
    /// One structured JSON log line for this request.
    pub fn log_line(&self) -> String {
        let line = LogLine {
            ts_ms: now_ms(),
            event: "request",
            request_id: &self.request_id,
            alias: &self.alias,
            backend: self.backend.as_deref(),
            reason: &self.reason,
            status: self.status,
            ms: self.latency_ms,
            wait_ms: self.wait_ms,
            retries: self.retries,
            partial: self.partial,
            tokens: self.total_tokens,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            cost_usd: self.cost_usd,
            skipped: &self.skipped,
            attempts: &self.attempts,
            fallbacks_tried: &self.fallbacks_tried,
        };
        serde_json::to_string(&line).unwrap_or_else(|_| "{}".to_string())
    }
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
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
