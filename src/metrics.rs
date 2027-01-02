use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use crate::decision::RoutingDecision;
use crate::queue::QueueSnapshot;
use crate::resilience::BackendSnapshot;

const DURATION_BUCKETS: [f64; 12] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];
const WAIT_BUCKETS: [f64; 9] = [0.0, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0];

/// Prometheus style histogram with cumulative buckets kept up to date on observe.
#[derive(Clone)]
struct Histogram {
    bounds: &'static [f64],
    buckets: Vec<u64>,
    sum: f64,
    count: u64,
}

impl Default for Histogram {
    fn default() -> Histogram {
        Histogram {
            bounds: &[],
            buckets: Vec::new(),
            sum: 0.0,
            count: 0,
        }
    }
}

impl Histogram {
    fn new(bounds: &'static [f64]) -> Histogram {
        Histogram {
            bounds,
            buckets: vec![0; bounds.len()],
            sum: 0.0,
            count: 0,
        }
    }

    fn observe(&mut self, value: f64) {
        for (index, bound) in self.bounds.iter().enumerate() {
            if value <= *bound {
                self.buckets[index] += 1;
            }
        }
        self.sum += value;
        self.count += 1;
    }
}

/// In-process Prometheus metrics for the gateway. No external crate.
#[derive(Default)]
pub struct Metrics {
    requests: Mutex<BTreeMap<(String, String, String), u64>>,
    duration: Mutex<BTreeMap<String, Histogram>>,
    tokens: Mutex<BTreeMap<(String, String, String), u64>>,
    cost: Mutex<BTreeMap<(String, String), f64>>,
    wait: Mutex<Histogram>,
    retries: Mutex<BTreeMap<(String, String), u64>>,
    rate_limited: Mutex<BTreeMap<(String, String), u64>>,
}

impl Metrics {
    pub fn new() -> Metrics {
        Metrics {
            wait: Mutex::new(Histogram::new(&WAIT_BUCKETS)),
            ..Metrics::default()
        }
    }

    /// Count one finished chat request and observe its total time and queue wait.
    pub fn observe_request(&self, decision: &RoutingDecision) {
        let route = if decision.alias.is_empty() {
            "unknown".to_string()
        } else {
            decision.alias.clone()
        };
        let backend = decision
            .backend
            .clone()
            .unwrap_or_else(|| "none".to_string());
        let status = decision.status.to_string();
        {
            let mut requests = self
                .requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *requests
                .entry((route.clone(), backend, status))
                .or_insert(0) += 1;
        }
        {
            let mut duration = self
                .duration
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            duration
                .entry(route.clone())
                .or_insert_with(|| Histogram::new(&DURATION_BUCKETS))
                .observe(decision.latency_ms as f64 / 1000.0);
        }
        {
            let mut wait = self
                .wait
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            wait.observe(decision.wait_ms as f64 / 1000.0);
        }
        if !decision.fallbacks_tried.is_empty() {
            let mut retries = self
                .retries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for failed_backend in &decision.fallbacks_tried {
                *retries
                    .entry((route.clone(), failed_backend.clone()))
                    .or_insert(0) += 1;
            }
        }
    }

    /// Add tokens and cost for one finished request.
    pub fn observe_tokens_cost(
        &self,
        key: &str,
        backend: &str,
        prompt_tokens: u32,
        completion_tokens: u32,
        cost_usd: f64,
    ) {
        if prompt_tokens > 0 {
            let mut tokens = self
                .tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *tokens
                .entry((key.to_string(), backend.to_string(), "prompt".to_string()))
                .or_insert(0) += u64::from(prompt_tokens);
        }
        if completion_tokens > 0 {
            let mut tokens = self
                .tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *tokens
                .entry((
                    key.to_string(),
                    backend.to_string(),
                    "completion".to_string(),
                ))
                .or_insert(0) += u64::from(completion_tokens);
        }
        let mut cost = self
            .cost
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cost
            .entry((key.to_string(), backend.to_string()))
            .or_insert(0.0) += cost_usd;
    }

    /// Count one request rejected by a per key limit.
    pub fn inc_rate_limited(&self, key: &str, limit: &str) {
        let mut rate_limited = self
            .rate_limited
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *rate_limited
            .entry((key.to_string(), limit.to_string()))
            .or_insert(0) += 1;
    }

    /// Render the whole registry in the Prometheus text exposition format.
    pub fn render(&self, backends: &[BackendSnapshot], queue: &QueueSnapshot) -> String {
        let mut out = String::new();
        let requests = self
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut lines = String::new();
        for ((route, backend, status), value) in &requests {
            let _ = writeln!(
                lines,
                "router_requests_total{{{}}} {value}",
                labels(&[
                    ("route", route.as_str()),
                    ("backend", backend.as_str()),
                    ("status", status.as_str())
                ])
            );
        }
        header(
            &mut out,
            "router_requests_total",
            "counter",
            "Chat requests by route, final backend and HTTP status.",
            &lines,
        );

        let duration = self
            .duration
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut lines = String::new();
        for (route, histogram) in &duration {
            write_histogram(
                &mut lines,
                "router_request_duration_seconds",
                &[("route", route.as_str())],
                histogram,
            );
        }
        header(
            &mut out,
            "router_request_duration_seconds",
            "histogram",
            "Chat request duration in seconds, from request start to response end.",
            &lines,
        );

        let tokens = self
            .tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut lines = String::new();
        for ((key, backend, kind), value) in &tokens {
            let _ = writeln!(
                lines,
                "router_tokens_total{{{}}} {value}",
                labels(&[
                    ("key", key.as_str()),
                    ("backend", backend.as_str()),
                    ("kind", kind.as_str())
                ])
            );
        }
        header(
            &mut out,
            "router_tokens_total",
            "counter",
            "Tokens by API key, backend and kind (prompt or completion).",
            &lines,
        );

        let cost = self
            .cost
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut lines = String::new();
        for ((key, backend), value) in &cost {
            let _ = writeln!(
                lines,
                "router_cost_usd_total{{{}}} {}",
                labels(&[("key", key.as_str()), ("backend", backend.as_str())]),
                format_cost(*value)
            );
        }
        header(
            &mut out,
            "router_cost_usd_total",
            "counter",
            "Cost in USD by API key and backend.",
            &lines,
        );

        let mut lines = String::new();
        for backend in backends {
            let value = match backend.state.as_str() {
                "closed" => 0,
                "half-open" => 1,
                _ => 2,
            };
            let _ = writeln!(
                lines,
                "router_breaker_state{{{}}} {value}",
                labels(&[("backend", backend.name.as_str())])
            );
        }
        header(
            &mut out,
            "router_breaker_state",
            "gauge",
            "Breaker state per backend: 0 closed, 1 half-open, 2 open.",
            &lines,
        );

        let mut lines = String::new();
        for backend in backends {
            let _ = writeln!(
                lines,
                "router_breaker_opens_total{{{}}} {}",
                labels(&[("backend", backend.name.as_str())]),
                backend.breaker_opens
            );
        }
        header(
            &mut out,
            "router_breaker_opens_total",
            "counter",
            "Times the breaker opened per backend.",
            &lines,
        );

        let mut lines = String::new();
        for backend in backends {
            let _ = writeln!(
                lines,
                "router_health_check_failures_total{{{}}} {}",
                labels(&[("backend", backend.name.as_str())]),
                backend.health_failures_total
            );
        }
        header(
            &mut out,
            "router_health_check_failures_total",
            "counter",
            "Failed active health checks per backend.",
            &lines,
        );

        let lines = format!(
            "router_queue_depth{{state=\"active\"}} {}\nrouter_queue_depth{{state=\"waiting\"}} {}\n",
            queue.active, queue.waiting
        );
        header(
            &mut out,
            "router_queue_depth",
            "gauge",
            "Queue depth: running requests and requests waiting for a slot.",
            &lines,
        );

        let wait = self
            .wait
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut lines = String::new();
        write_histogram(&mut lines, "router_queue_wait_seconds", &[], &wait);
        header(
            &mut out,
            "router_queue_wait_seconds",
            "histogram",
            "Time a request waited in the queue for a concurrency slot, in seconds.",
            &lines,
        );

        let retries = self
            .retries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut lines = String::new();
        for ((route, backend), value) in &retries {
            let _ = writeln!(
                lines,
                "router_retries_total{{{}}} {value}",
                labels(&[("route", route.as_str()), ("backend", backend.as_str())])
            );
        }
        header(
            &mut out,
            "router_retries_total",
            "counter",
            "Retries after a failed attempt, by route and failed backend.",
            &lines,
        );

        let rate_limited = self
            .rate_limited
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut lines = String::new();
        for ((key, limit), value) in &rate_limited {
            let _ = writeln!(
                lines,
                "router_rate_limited_total{{{}}} {value}",
                labels(&[("key", key.as_str()), ("limit", limit.as_str())])
            );
        }
        header(
            &mut out,
            "router_rate_limited_total",
            "counter",
            "Requests rejected with 429 by key and limit name.",
            &lines,
        );

        out
    }
}

fn header(out: &mut String, name: &str, kind: &str, help: &str, lines: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
    out.push_str(lines);
}

fn labels(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{name}=\"{}\"", escape_label_value(value)))
        .collect::<Vec<_>>()
        .join(",")
}

fn escape_label_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn bound_label(bound: f64) -> String {
    if bound.fract() == 0.0 {
        format!("{bound:.0}")
    } else {
        format!("{bound}")
    }
}

fn format_cost(value: f64) -> String {
    let rounded = (value * 1e9).round() / 1e9;
    let text = format!("{rounded:.9}");
    let trimmed = text.trim_end_matches('0');
    if trimmed.ends_with('.') {
        format!("{trimmed}0")
    } else {
        trimmed.to_string()
    }
}

fn write_histogram(
    out: &mut String,
    name: &str,
    extra_labels: &[(&str, &str)],
    histogram: &Histogram,
) {
    for (index, bound) in histogram.bounds.iter().enumerate() {
        let mut pairs: Vec<(&str, &str)> = extra_labels.to_vec();
        let bound_text = bound_label(*bound);
        pairs.push(("le", bound_text.as_str()));
        let _ = writeln!(
            out,
            "{name}_bucket{{{}}} {}",
            labels(&pairs),
            histogram.buckets[index]
        );
    }
    let mut pairs: Vec<(&str, &str)> = extra_labels.to_vec();
    pairs.push(("le", "+Inf"));
    let _ = writeln!(
        out,
        "{name}_bucket{{{}}} {}",
        labels(&pairs),
        histogram.count
    );
    let base = if extra_labels.is_empty() {
        String::new()
    } else {
        format!("{{{}}}", labels(extra_labels))
    };
    let _ = writeln!(out, "{name}_sum{base} {}", format_cost(histogram.sum));
    let _ = writeln!(out, "{name}_count{base} {}", histogram.count);
}
