use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;

use crate::config::{BackendConfig, Config};
use crate::decision::{log_event, now_ms, SkippedEntry};

/// Number of recent request latencies used for the rolling mean.
pub const LATENCY_WINDOW: usize = 20;

/// The breaker wait can grow to at most this many times the configured `open_ms`.
pub const MAX_OPEN_MULTIPLIER: u64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

impl BreakerState {
    pub fn as_str(self) -> &'static str {
        match self {
            BreakerState::Closed => "closed",
            BreakerState::Open => "open",
            BreakerState::HalfOpen => "half-open",
        }
    }
}

/// Result of checking a backend before routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Available { probe: bool },
    Skip(String),
}

/// Result of asking to start an attempt on a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Allowed { probe: bool },
    Skip(String),
}

/// Public view of one backend for the admin page.
#[derive(Debug, Clone, Serialize)]
pub struct BackendSnapshot {
    pub name: String,
    pub state: String,
    pub failures: u32,
    pub health_failures: u32,
    pub health_failures_total: u64,
    pub max_failures: u32,
    pub breaker_opens: u64,
    pub last_check_ms: Option<u128>,
    pub last_check_ok: Option<bool>,
    pub last_check_latency_ms: Option<u64>,
    pub rolling_latency_ms: u64,
    pub latency_samples: usize,
    pub open_remaining_ms: u64,
    pub probe_in_flight: bool,
}

struct Inner {
    state: BreakerState,
    consecutive_failures: u32,
    health_failures: u32,
    health_failures_total: u64,
    breaker_opens: u64,
    open_until: Option<Instant>,
    open_duration_ms: u64,
    probe_in_flight: bool,
    last_check_ms: Option<u128>,
    last_check_ok: Option<bool>,
    last_check_latency_ms: Option<u64>,
    samples: VecDeque<u64>,
}

/// Live state for one backend: breaker, health check result and rolling latency.
pub struct BackendRuntime {
    name: String,
    max_failures: u32,
    open_ms: u64,
    inner: Mutex<Inner>,
}

impl BackendRuntime {
    fn new(config: &BackendConfig) -> BackendRuntime {
        BackendRuntime {
            name: config.name.clone(),
            max_failures: config.max_failures,
            open_ms: config.open_ms,
            inner: Mutex::new(Inner {
                state: BreakerState::Closed,
                consecutive_failures: 0,
                health_failures: 0,
                health_failures_total: 0,
                breaker_opens: 0,
                open_until: None,
                open_duration_ms: config.open_ms,
                probe_in_flight: false,
                last_check_ms: None,
                last_check_ok: None,
                last_check_latency_ms: None,
                samples: VecDeque::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Log one breaker state change as a structured JSON line.
    fn log_change(&self, from: &str, to: BreakerState, reason: &str, breaker_opens: u64) {
        log_event(
            "breaker_change",
            json!({
                "backend": self.name,
                "from": from,
                "to": to.as_str(),
                "reason": reason,
                "breaker_opens": breaker_opens
            }),
        );
    }

    /// Move an expired open breaker to half-open.
    fn refresh(&self, inner: &mut Inner, now: Instant) {
        if inner.state == BreakerState::Open {
            if let Some(until) = inner.open_until {
                if now >= until {
                    inner.state = BreakerState::HalfOpen;
                    inner.open_until = None;
                    inner.probe_in_flight = false;
                    self.log_change(
                        "open",
                        BreakerState::HalfOpen,
                        "open wait elapsed",
                        inner.breaker_opens,
                    );
                }
            }
        }
    }

    fn skip_reason(inner: &Inner) -> String {
        if inner.last_check_ok == Some(false) {
            "health check failed".to_string()
        } else {
            "breaker open".to_string()
        }
    }

    /// Check whether this backend can take a request now. Does not reserve the half-open probe.
    pub fn check_availability(&self, now: Instant) -> Availability {
        let mut inner = self.lock();
        self.refresh(&mut inner, now);
        match inner.state {
            BreakerState::Closed => Availability::Available { probe: false },
            BreakerState::Open => Availability::Skip(Self::skip_reason(&inner)),
            BreakerState::HalfOpen => {
                if inner.probe_in_flight {
                    Availability::Skip("half-open probe already in flight".to_string())
                } else {
                    Availability::Available { probe: true }
                }
            }
        }
    }

    /// Ask to start an attempt. In half-open state this reserves the single probe slot.
    pub fn begin_attempt(&self, now: Instant) -> Admission {
        let mut inner = self.lock();
        self.refresh(&mut inner, now);
        match inner.state {
            BreakerState::Closed => Admission::Allowed { probe: false },
            BreakerState::Open => Admission::Skip(Self::skip_reason(&inner)),
            BreakerState::HalfOpen => {
                if inner.probe_in_flight {
                    Admission::Skip("half-open probe already in flight".to_string())
                } else {
                    inner.probe_in_flight = true;
                    Admission::Allowed { probe: true }
                }
            }
        }
    }

    fn close(&self, inner: &mut Inner, reason: &str) {
        let from = inner.state;
        inner.state = BreakerState::Closed;
        inner.open_until = None;
        inner.open_duration_ms = self.open_ms;
        inner.probe_in_flight = false;
        inner.consecutive_failures = 0;
        inner.health_failures = 0;
        if from != BreakerState::Closed {
            self.log_change(
                from.as_str(),
                BreakerState::Closed,
                reason,
                inner.breaker_opens,
            );
        }
    }

    fn open(&self, inner: &mut Inner, now: Instant, reason: &str) {
        let from = inner.state;
        inner.state = BreakerState::Open;
        inner.open_duration_ms = self.open_ms;
        inner.open_until = Some(now + Duration::from_millis(self.open_ms));
        inner.breaker_opens += 1;
        inner.consecutive_failures = 0;
        inner.probe_in_flight = false;
        self.log_change(
            from.as_str(),
            BreakerState::Open,
            reason,
            inner.breaker_opens,
        );
    }

    /// Open again after a failed half-open probe. The wait doubles up to the cap.
    fn reopen_with_backoff(&self, inner: &mut Inner, now: Instant, reason: &str) {
        let cap = self.open_ms.saturating_mul(MAX_OPEN_MULTIPLIER);
        let next = inner
            .open_duration_ms
            .saturating_mul(2)
            .clamp(self.open_ms, cap);
        let from = inner.state;
        inner.state = BreakerState::Open;
        inner.open_duration_ms = next;
        inner.open_until = Some(now + Duration::from_millis(next));
        inner.breaker_opens += 1;
        inner.consecutive_failures = 0;
        inner.probe_in_flight = false;
        self.log_change(
            from.as_str(),
            BreakerState::Open,
            reason,
            inner.breaker_opens,
        );
    }

    fn push_sample(inner: &mut Inner, latency_ms: u64) {
        if inner.samples.len() == LATENCY_WINDOW {
            inner.samples.pop_front();
        }
        inner.samples.push_back(latency_ms);
    }

    /// Record a successful request. In half-open state this closes the breaker and resets counters.
    pub fn record_request_success(&self, was_probe: bool, latency_ms: u64) {
        let mut inner = self.lock();
        Self::push_sample(&mut inner, latency_ms);
        inner.consecutive_failures = 0;
        if was_probe || inner.state == BreakerState::HalfOpen {
            self.close(&mut inner, "probe succeeded");
        } else if inner.state == BreakerState::Open {
            inner.probe_in_flight = false;
        }
    }

    /// Record a failed request. This opens the breaker at `max_failures` or on a failed probe.
    pub fn record_request_failure(&self, now: Instant, was_probe: bool) {
        let mut inner = self.lock();
        if was_probe || inner.state == BreakerState::HalfOpen {
            self.reopen_with_backoff(&mut inner, now, "probe failed");
        } else if inner.state == BreakerState::Closed {
            inner.consecutive_failures += 1;
            if inner.consecutive_failures >= self.max_failures {
                self.open(&mut inner, now, "request failures reached max_failures");
            }
        }
    }

    /// Record one active health check result.
    pub fn record_health_result(&self, now: Instant, ok: bool, latency_ms: u64) {
        let mut inner = self.lock();
        inner.last_check_ms = Some(now_ms());
        inner.last_check_ok = Some(ok);
        inner.last_check_latency_ms = Some(latency_ms);
        if ok {
            inner.health_failures = 0;
            match inner.state {
                BreakerState::Closed => {}
                BreakerState::Open => {
                    if inner.open_until.is_none_or(|until| now >= until) {
                        self.close(&mut inner, "health check ok after open wait");
                    }
                }
                BreakerState::HalfOpen => self.close(&mut inner, "health check probe ok"),
            }
        } else {
            inner.health_failures += 1;
            inner.health_failures_total += 1;
            match inner.state {
                BreakerState::Closed => self.open(&mut inner, now, "health check failed"),
                BreakerState::Open => {
                    if inner.open_until.is_none_or(|until| now >= until) {
                        self.reopen_with_backoff(&mut inner, now, "health check probe failed");
                    }
                }
                BreakerState::HalfOpen => {
                    self.reopen_with_backoff(&mut inner, now, "health check probe failed")
                }
            }
        }
    }

    /// Mean of the last `LATENCY_WINDOW` request latencies, or the last health check latency
    /// when no request has completed yet.
    pub fn rolling_latency_ms(&self) -> u64 {
        let inner = self.lock();
        if !inner.samples.is_empty() {
            let sum: u64 = inner.samples.iter().sum();
            sum / inner.samples.len() as u64
        } else {
            inner.last_check_latency_ms.unwrap_or(0)
        }
    }

    pub fn snapshot(&self, now: Instant) -> BackendSnapshot {
        let mut inner = self.lock();
        self.refresh(&mut inner, now);
        let samples: Vec<u64> = inner.samples.iter().copied().collect();
        let rolling_latency_ms = if samples.is_empty() {
            inner.last_check_latency_ms.unwrap_or(0)
        } else {
            samples.iter().sum::<u64>() / samples.len() as u64
        };
        let open_remaining_ms = match (inner.state, inner.open_until) {
            (BreakerState::Open, Some(until)) => until
                .saturating_duration_since(now)
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
            _ => 0,
        };
        BackendSnapshot {
            name: self.name.clone(),
            state: inner.state.as_str().to_string(),
            failures: inner.consecutive_failures,
            health_failures: inner.health_failures,
            health_failures_total: inner.health_failures_total,
            max_failures: self.max_failures,
            breaker_opens: inner.breaker_opens,
            last_check_ms: inner.last_check_ms,
            last_check_ok: inner.last_check_ok,
            last_check_latency_ms: inner.last_check_latency_ms,
            rolling_latency_ms,
            latency_samples: samples.len(),
            open_remaining_ms,
            probe_in_flight: inner.probe_in_flight,
        }
    }
}

/// Live state for every configured backend, keyed by backend name.
pub struct BackendRegistry {
    backends: HashMap<String, Arc<BackendRuntime>>,
    order: Vec<String>,
}

impl BackendRegistry {
    pub fn from_config(config: &Config) -> BackendRegistry {
        let mut backends = HashMap::new();
        let mut order = Vec::new();
        for backend in &config.backends {
            backends.insert(backend.name.clone(), Arc::new(BackendRuntime::new(backend)));
            order.push(backend.name.clone());
        }
        BackendRegistry { backends, order }
    }

    pub fn get(&self, name: &str) -> Option<&Arc<BackendRuntime>> {
        self.backends.get(name)
    }

    /// Live state in config order.
    pub fn snapshots(&self, now: Instant) -> Vec<BackendSnapshot> {
        self.order
            .iter()
            .filter_map(|name| self.backends.get(name))
            .map(|backend| backend.snapshot(now))
            .collect()
    }
}

/// True when a retry is safe and another attempt can run.
/// A retry is safe only while no byte of the response has been sent to the client.
pub fn should_retry(
    bytes_sent: bool,
    attempts_made: u32,
    max_attempts: u32,
    has_next: bool,
) -> bool {
    !bytes_sent && attempts_made < max_attempts && has_next
}

/// Exponential backoff with full jitter: wait a random time between 0 and the capped delay.
pub fn backoff_delay_ms(attempts_made: u32, base_ms: u64, max_ms: u64) -> u64 {
    let shift = attempts_made.saturating_sub(1).min(20);
    let delay = base_ms.saturating_mul(1u64 << shift).min(max_ms);
    if delay == 0 {
        return 0;
    }
    random_fraction_of(delay)
}

fn random_fraction_of(max: u64) -> u64 {
    static STATE: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
    let mut x = STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
        ^ SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::from(d.subsec_nanos()))
            .unwrap_or_default();
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    let value = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
    value % (max + 1)
}

/// Build a skipped entry with a plain reason.
pub fn skipped(backend: &str, reason: impl Into<String>) -> SkippedEntry {
    SkippedEntry {
        backend: backend.to_string(),
        reason: reason.into(),
    }
}
