mod common;

use model_router_gateway::config::{Config, RateLimitsConfig};
use model_router_gateway::limits::{KeyLimits, LimitKind, Limiter, DAY_MS, MINUTE_MS};
use model_router_gateway::metrics::Metrics;
use model_router_gateway::queue::QueueSnapshot;
use model_router_gateway::resilience::BackendSnapshot;
use model_router_gateway::usage::{day_string, UsageTracker};

fn sample_limits() -> RateLimitsConfig {
    Config::parse(&common::base_config())
        .expect("base config")
        .rate_limits
}

fn limits(req: u64, tok: u64, day: u64) -> KeyLimits {
    KeyLimits {
        requests_per_minute: req,
        tokens_per_minute: tok,
        daily_token_quota: day,
    }
}

#[test]
fn key_limits_use_defaults_and_overrides() {
    let config = sample_limits();
    let unknown = KeyLimits::for_key(&config, "ghost");
    assert_eq!(unknown.requests_per_minute, 60);
    assert_eq!(unknown.tokens_per_minute, 60000);
    assert_eq!(unknown.daily_token_quota, 500000);

    let dev = KeyLimits::for_key(&config, "dev");
    assert_eq!(dev.requests_per_minute, 120);
    assert_eq!(dev.tokens_per_minute, 120000);
    assert_eq!(dev.daily_token_quota, 1000000);

    let batch = KeyLimits::for_key(&config, "batch");
    assert_eq!(batch.requests_per_minute, 10);
    assert_eq!(batch.tokens_per_minute, 5000);
    assert_eq!(batch.daily_token_quota, 20000);
}

#[test]
fn request_window_allows_up_to_limit_then_rejects_with_reset() {
    let limiter = Limiter::new();
    let limits = limits(2, 1000, 10000);
    let now = 1_700_000_000_000u64;
    let minute_start = now / MINUTE_MS * MINUTE_MS;
    let minute_end = minute_start + MINUTE_MS;

    assert!(limiter.check("dev", &limits, now).is_ok());
    assert!(limiter.check("dev", &limits, now + 5).is_ok());
    let rejection = limiter
        .check("dev", &limits, now + 10)
        .expect_err("third request in the minute must be rejected");
    assert_eq!(rejection.kind, LimitKind::RequestsPerMinute);
    assert_eq!(rejection.kind.as_str(), "requests_per_minute");
    assert_eq!(rejection.kind.window(), "minute");
    assert_eq!(rejection.limit, 2);
    assert_eq!(rejection.used, 2);
    assert_eq!(rejection.reset_at_ms, minute_end);
    let remaining_ms = minute_end - (now + 10);
    assert_eq!(rejection.retry_after_s, remaining_ms.div_ceil(1000));
    let message = rejection.message("dev");
    assert!(message.contains("key `dev`"), "{message}");
    assert!(message.contains("requests_per_minute"), "{message}");
    assert!(message.contains("2 requests per minute"), "{message}");
    assert!(message.contains("resets at"), "{message}");

    // A rejected request does not take a slot: still 2 used.
    let rejection = limiter
        .check("dev", &limits, now + 20)
        .expect_err("still rejected");
    assert_eq!(rejection.used, 2);

    // Next aligned minute window starts fresh.
    assert!(limiter.check("dev", &limits, minute_end).is_ok());
    assert!(limiter.check("dev", &limits, minute_end + 1).is_ok());
    assert!(limiter.check("dev", &limits, minute_end + 2).is_err());
}

#[test]
fn request_limit_at_exact_minute_boundary_is_checked_per_key() {
    let limiter = Limiter::new();
    let limits = limits(1, 1000, 10000);
    let now = 600_000u64;
    assert!(limiter.check("a", &limits, now).is_ok());
    assert!(
        limiter.check("b", &limits, now).is_ok(),
        "other key has its own window"
    );
    assert!(limiter.check("a", &limits, now).is_err());
    assert!(limiter.check("a", &limits, now + MINUTE_MS).is_ok());
}

#[test]
fn token_window_rejects_before_request_limit_and_resets_next_minute() {
    let limiter = Limiter::new();
    let limits = limits(10, 20, 10000);
    let now = 1_700_000_000_000u64;
    let minute_end = (now / MINUTE_MS + 1) * MINUTE_MS;

    assert!(limiter.check("dev", &limits, now).is_ok());
    limiter.record_tokens("dev", 20, now + 1);
    let rejection = limiter
        .check("dev", &limits, now + 2)
        .expect_err("token limit reached");
    assert_eq!(rejection.kind, LimitKind::TokensPerMinute);
    assert_eq!(rejection.limit, 20);
    assert_eq!(rejection.used, 20);
    assert_eq!(rejection.reset_at_ms, minute_end);

    // Rejected request did not count a request slot: used requests stays 1.
    let snapshot = limiter.snapshot(now + 2, &sample_limits());
    let dev = snapshot.iter().find(|s| s.key == "dev").expect("dev entry");
    assert_eq!(dev.used_requests, 1);
    assert_eq!(dev.used_tokens, 20);
    assert_eq!(dev.used_daily_tokens, 20);

    // New minute: the minute token window is empty again, day tokens remain.
    assert!(limiter.check("dev", &limits, minute_end).is_ok());
    let snapshot = limiter.snapshot(minute_end, &sample_limits());
    let dev = snapshot.iter().find(|s| s.key == "dev").expect("dev entry");
    assert_eq!(dev.used_tokens, 0);
    assert_eq!(dev.used_daily_tokens, 20);
}

#[test]
fn daily_quota_rejects_and_resets_at_next_utc_day() {
    let limiter = Limiter::new();
    let limits = limits(100, 10000, 30);
    let day_start = 1_700_000_000_000u64 / DAY_MS * DAY_MS;
    let day_end = day_start + DAY_MS;

    assert!(limiter.check("batch", &limits, day_start).is_ok());
    limiter.record_tokens("batch", 30, day_start + 10);
    let rejection = limiter
        .check("batch", &limits, day_start + 20)
        .expect_err("daily quota reached");
    assert_eq!(rejection.kind, LimitKind::DailyQuota);
    assert_eq!(rejection.kind.as_str(), "daily_token_quota");
    assert_eq!(rejection.kind.window(), "day");
    assert_eq!(rejection.limit, 30);
    assert_eq!(rejection.used, 30);
    assert_eq!(rejection.reset_at_ms, day_end);
    assert!(
        rejection.retry_after_s >= 1 && rejection.retry_after_s <= DAY_MS / 1000,
        "retry_after {} s",
        rejection.retry_after_s
    );

    // Next UTC day: quota is fresh.
    assert!(limiter.check("batch", &limits, day_end).is_ok());
    let snapshot = limiter.snapshot(day_end, &sample_limits());
    let batch = snapshot
        .iter()
        .find(|s| s.key == "batch")
        .expect("batch entry");
    assert_eq!(batch.used_daily_tokens, 0);
    assert_eq!(batch.used_requests, 1);
}

#[test]
fn snapshot_lists_configured_keys_even_before_use() {
    let limiter = Limiter::new();
    let config = sample_limits();
    let snapshot = limiter.snapshot(1_000u64, &config);
    let keys: Vec<&str> = snapshot.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, vec!["batch", "dev"]);
    for entry in &snapshot {
        assert_eq!(entry.used_requests, 0);
        assert_eq!(entry.used_tokens, 0);
        assert_eq!(entry.used_daily_tokens, 0);
        assert!(entry.minute_reset_at_ms > 1_000);
        assert!(entry.day_reset_at_ms > 1_000);
    }
}

#[test]
fn usage_tracker_keeps_since_start_by_key_by_backend_and_days() {
    let tracker = UsageTracker::new();
    let day_one = 1_700_000_000_000u64;
    let day_two = day_one + DAY_MS;
    tracker.record(day_one, "dev", "mock-a", 4, 8, 0.0024);
    tracker.record(day_one, "dev", "mock-b", 10, 20, 0.015);
    tracker.record(day_two, "batch", "mock-a", 6, 6, 0.0024);

    let snapshot = tracker.snapshot();
    assert_eq!(snapshot.since_start.requests, 3);
    assert_eq!(snapshot.since_start.tokens_in, 20);
    assert_eq!(snapshot.since_start.tokens_out, 34);
    assert!(
        (snapshot.since_start.cost_usd - 0.0198).abs() < 1e-9,
        "{}",
        snapshot.since_start.cost_usd
    );

    let dev = snapshot
        .by_key
        .iter()
        .find(|u| u.key == "dev")
        .expect("dev");
    assert_eq!(dev.totals.requests, 2);
    assert_eq!(dev.totals.tokens_in, 14);
    assert_eq!(dev.totals.tokens_out, 28);
    assert!((dev.totals.cost_usd - 0.0174).abs() < 1e-9);

    let batch = snapshot
        .by_key
        .iter()
        .find(|u| u.key == "batch")
        .expect("batch");
    assert_eq!(batch.totals.requests, 1);
    assert_eq!(batch.totals.tokens_in, 6);

    let mock_a = snapshot
        .by_backend
        .iter()
        .find(|u| u.backend == "mock-a")
        .expect("mock-a");
    assert_eq!(mock_a.totals.requests, 2);
    assert_eq!(mock_a.totals.tokens_in, 10);
    assert_eq!(mock_a.totals.tokens_out, 14);
    assert!((mock_a.totals.cost_usd - 0.0048).abs() < 1e-9);

    let mock_b = snapshot
        .by_backend
        .iter()
        .find(|u| u.backend == "mock-b")
        .expect("mock-b");
    assert_eq!(mock_b.totals.requests, 1);
    assert!((mock_b.totals.cost_usd - 0.015).abs() < 1e-9);

    assert_eq!(snapshot.days.len(), 2);
    assert_eq!(snapshot.days[0].day, "2023-11-14");
    assert_eq!(snapshot.days[0].totals.requests, 2);
    assert_eq!(snapshot.days[1].day, "2023-11-15");
    assert_eq!(snapshot.days[1].totals.requests, 1);
}

#[test]
fn day_string_uses_utc_days() {
    assert_eq!(day_string(0), "1970-01-01");
    assert_eq!(day_string(DAY_MS - 1), "1970-01-01");
    assert_eq!(day_string(DAY_MS), "1970-01-02");
    assert_eq!(day_string(1_700_000_000_000), "2023-11-14");
    assert_eq!(day_string(1_700_000_000_000 + DAY_MS), "2023-11-15");
}

fn sample_backend(name: &str, state: &str) -> BackendSnapshot {
    BackendSnapshot {
        name: name.to_string(),
        state: state.to_string(),
        failures: 0,
        health_failures: 0,
        health_failures_total: 2,
        max_failures: 3,
        breaker_opens: 1,
        last_check_ms: Some(1),
        last_check_ok: Some(true),
        last_check_latency_ms: Some(3),
        rolling_latency_ms: 3,
        latency_samples: 1,
        open_remaining_ms: 0,
        probe_in_flight: false,
    }
}

#[test]
fn metrics_render_prints_all_metric_names_even_when_empty() {
    let metrics = Metrics::new();
    let queue = QueueSnapshot {
        active: 1,
        waiting: 2,
        max_concurrent: 8,
        queue_size: 64,
    };
    let backends = vec![
        sample_backend("mock-a", "closed"),
        sample_backend("mock-b", "open"),
    ];
    let text = metrics.render(&backends, &queue);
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
            text.contains(&format!("# HELP {name} ")),
            "missing HELP for {name}"
        );
        assert!(
            text.contains(&format!("# TYPE {name} ")),
            "missing TYPE for {name}"
        );
    }
    assert!(text.contains("router_breaker_state{backend=\"mock-a\"} 0"));
    assert!(text.contains("router_breaker_state{backend=\"mock-b\"} 2"));
    assert!(text.contains("router_breaker_opens_total{backend=\"mock-a\"} 1"));
    assert!(text.contains("router_health_check_failures_total{backend=\"mock-a\"} 2"));
    assert!(text.contains("router_queue_depth{state=\"active\"} 1"));
    assert!(text.contains("router_queue_depth{state=\"waiting\"} 2"));
    assert!(text.contains("router_queue_wait_seconds_count 0"));
}

#[test]
fn metrics_render_escapes_labels_and_formats_values() {
    let metrics = Metrics::new();
    metrics.inc_rate_limited("bad\"key", "requests_per_minute");
    metrics.inc_rate_limited("bad\"key", "requests_per_minute");
    let text = metrics.render(
        &[],
        &QueueSnapshot {
            active: 0,
            waiting: 0,
            max_concurrent: 1,
            queue_size: 1,
        },
    );
    assert!(
        text.contains(
            "router_rate_limited_total{key=\"bad\\\"key\",limit=\"requests_per_minute\"} 2"
        ),
        "{text}"
    );
}
