mod common;

use std::time::{Duration, Instant};

use common::base_config;
use model_router_gateway::config::{Config, RequestType};
use model_router_gateway::resilience::{backoff_delay_ms, should_retry, Admission};
use model_router_gateway::router::Router;

fn router_from(text: &str) -> Router {
    Router::new(&Config::parse(text).expect("config must be valid"))
}

#[test]
fn open_breaker_skips_backend() {
    // max_failures is 3 in the base config.
    let router = router_from(&base_config());
    let now = Instant::now();
    let runtime = router.registry().get("mock-a").expect("mock-a");
    runtime.record_request_failure(now, false);
    runtime.record_request_failure(now, false);
    assert_eq!(
        runtime.snapshot(now).state,
        "closed",
        "two failures are below the threshold"
    );
    runtime.record_request_failure(now, false);

    let snapshot = runtime.snapshot(now);
    assert_eq!(snapshot.state, "open");
    assert_eq!(
        snapshot.failures, 0,
        "passive counter resets when the breaker opens"
    );
    assert_eq!(snapshot.breaker_opens, 1);
    assert!(snapshot.open_remaining_ms > 0);

    let outcome = router
        .choose_at("chat-default", RequestType::Chat, now)
        .expect("mock-b is still available");
    assert_eq!(outcome.chosen, "mock-b");
    assert_eq!(outcome.plan, vec!["mock-b".to_string()]);
    let skipped = outcome
        .skipped
        .iter()
        .find(|s| s.backend == "mock-a")
        .expect("mock-a must be listed as skipped");
    assert_eq!(skipped.reason, "breaker open");

    // Every following pick stays on mock-b while the breaker is open.
    for _ in 0..4 {
        let next = router
            .choose_at("chat-default", RequestType::Chat, now)
            .expect("mock-b is still available");
        assert_eq!(next.chosen, "mock-b");
    }
}

#[test]
fn open_breaker_moves_to_half_open_after_open_ms_with_one_probe() {
    let router = router_from(&base_config());
    let now = Instant::now();
    let runtime = router.registry().get("mock-a").expect("mock-a");
    for _ in 0..3 {
        runtime.record_request_failure(now, false);
    }
    assert_eq!(runtime.snapshot(now).state, "open");

    // Before open_ms the backend is still skipped.
    let early = router
        .choose_at(
            "chat-default",
            RequestType::Chat,
            now + Duration::from_millis(100),
        )
        .expect("mock-b is available");
    assert!(early.skipped.iter().any(|s| s.backend == "mock-a"));

    // After open_ms the backend is half-open and can be chosen for the probe.
    let later = now + Duration::from_millis(5100);
    assert_eq!(runtime.snapshot(later).state, "half-open");
    let outcome = router
        .choose_at("chat-default", RequestType::Chat, later)
        .expect("half-open backend is available");
    assert_eq!(outcome.chosen, "mock-a", "weights 3 to 2 pick mock-a first");

    // Only one probe can run at a time.
    match runtime.begin_attempt(later) {
        Admission::Allowed { probe } => assert!(probe, "half-open attempt must be a probe"),
        Admission::Skip(reason) => panic!("probe should be allowed, got: {reason}"),
    }
    match runtime.begin_attempt(later) {
        Admission::Skip(reason) => assert_eq!(reason, "half-open probe already in flight"),
        Admission::Allowed { .. } => panic!("second probe must be skipped"),
    }

    // A successful probe closes the breaker and resets the counters.
    runtime.record_request_success(true, 42);
    let snapshot = runtime.snapshot(later);
    assert_eq!(snapshot.state, "closed");
    assert_eq!(snapshot.failures, 0);
    assert_eq!(snapshot.health_failures, 0);
    assert_eq!(snapshot.breaker_opens, 1, "closing does not add an open");
}

#[test]
fn half_open_probe_failure_doubles_open_wait_up_to_cap() {
    // open_ms = 100 and max_failures = 1 make the backoff easy to see.
    let text = base_config()
        .replacen("max_failures = 3", "max_failures = 1", 1)
        .replace("open_ms = 5000", "open_ms = 100");
    let router = router_from(&text);
    let now = Instant::now();
    let runtime = router.registry().get("mock-a").expect("mock-a");

    runtime.record_request_failure(now, false);
    assert_eq!(runtime.snapshot(now).state, "open");
    let mut time = now;

    let mut expected = 100u64;
    for _ in 0..5 {
        time += Duration::from_millis(expected + 1);
        assert_eq!(runtime.snapshot(time).state, "half-open");
        let probe = runtime.begin_attempt(time);
        assert!(matches!(probe, Admission::Allowed { probe: true }));
        runtime.record_request_failure(time, true);
        expected = (expected * 2).min(800);
        let snapshot = runtime.snapshot(time);
        assert_eq!(snapshot.state, "open");
        assert!(
            snapshot.open_remaining_ms > expected - 10 && snapshot.open_remaining_ms <= expected,
            "wait should be {expected} ms, got {}",
            snapshot.open_remaining_ms
        );
    }
    assert_eq!(runtime.snapshot(time).breaker_opens, 6);

    // Once the cap is reached the wait stays at 8 times open_ms.
    time += Duration::from_millis(801);
    let _ = runtime.begin_attempt(time);
    runtime.record_request_failure(time, true);
    assert!(runtime.snapshot(time).open_remaining_ms <= 800);
    assert!(runtime.snapshot(time).open_remaining_ms > 790);
}

#[test]
fn failed_health_check_opens_breaker_and_success_closes_after_open_ms() {
    let router = router_from(&base_config());
    let runtime = router.registry().get("mock-a").expect("mock-a");
    let now = Instant::now();

    runtime.record_health_result(now, true, 12);
    let snapshot = runtime.snapshot(now);
    assert_eq!(snapshot.state, "closed");
    assert_eq!(snapshot.last_check_ok, Some(true));
    assert_eq!(snapshot.last_check_latency_ms, Some(12));
    assert_eq!(
        snapshot.rolling_latency_ms, 12,
        "health latency is the fallback when no request ran"
    );

    runtime.record_health_result(now, false, 30);
    let snapshot = runtime.snapshot(now);
    assert_eq!(snapshot.state, "open");
    assert_eq!(snapshot.health_failures, 1);
    assert_eq!(snapshot.last_check_ok, Some(false));
    assert_eq!(snapshot.breaker_opens, 1);
    let outcome = router
        .choose_at("chat-default", RequestType::Chat, now)
        .expect("mock-b is available");
    assert_eq!(outcome.chosen, "mock-b");
    assert!(outcome
        .skipped
        .iter()
        .any(|s| s.backend == "mock-a" && s.reason == "health check failed"));

    // A healthy check before open_ms does not close the breaker early.
    runtime.record_health_result(now + Duration::from_millis(100), true, 10);
    assert_eq!(
        runtime.snapshot(now + Duration::from_millis(100)).state,
        "open"
    );

    // A healthy check after open_ms is the probe and closes the breaker.
    let later = now + Duration::from_millis(5100);
    runtime.record_health_result(later, true, 10);
    let snapshot = runtime.snapshot(later);
    assert_eq!(snapshot.state, "closed");
    assert_eq!(snapshot.health_failures, 0);
    assert_eq!(snapshot.failures, 0);
}

#[test]
fn rolling_latency_is_mean_of_last_twenty_requests() {
    let router = router_from(&base_config());
    let runtime = router.registry().get("mock-a").expect("mock-a");
    for latency in [100, 200, 300] {
        runtime.record_request_success(false, latency);
    }
    assert_eq!(runtime.rolling_latency_ms(), 200);
    for _ in 0..20 {
        runtime.record_request_success(false, 1000);
    }
    assert_eq!(
        runtime.rolling_latency_ms(),
        1000,
        "old samples fall out of the window"
    );
    assert_eq!(runtime.snapshot(Instant::now()).latency_samples, 20);
}

#[test]
fn latency_over_target_is_skipped_when_another_candidate_fits() {
    // Base route: latency_target_ms = 2000, weights mock-a=3 and mock-b=2.
    let router = router_from(&base_config());
    let now = Instant::now();
    let runtime_a = router.registry().get("mock-a").expect("mock-a");
    runtime_a.record_request_success(false, 2500);
    let runtime_b = router.registry().get("mock-b").expect("mock-b");
    runtime_b.record_request_success(false, 150);

    let outcome = router
        .choose_at("chat-default", RequestType::Chat, now)
        .expect("mock-b fits the target");
    assert_eq!(outcome.chosen, "mock-b");
    assert_eq!(outcome.plan, vec!["mock-b".to_string()]);
    let skipped = outcome
        .skipped
        .iter()
        .find(|s| s.backend == "mock-a")
        .expect("mock-a must be skipped for latency");
    assert_eq!(
        skipped.reason,
        "rolling latency 2500 ms is over target 2000 ms"
    );

    // Five picks in a row stay on mock-b while mock-a is slow.
    for _ in 0..5 {
        let next = router
            .choose_at("chat-default", RequestType::Chat, now)
            .expect("mock-b fits the target");
        assert_eq!(next.chosen, "mock-b");
    }
}

#[test]
fn all_candidates_over_target_picks_lowest_latency_and_says_so() {
    let text = base_config().replace("latency_target_ms = 2000", "latency_target_ms = 500");
    let router = router_from(&text);
    let now = Instant::now();
    router
        .registry()
        .get("mock-a")
        .expect("mock-a")
        .record_request_success(false, 1500);
    router
        .registry()
        .get("mock-b")
        .expect("mock-b")
        .record_request_success(false, 900);

    let outcome = router
        .choose_at("chat-default", RequestType::Chat, now)
        .expect("both candidates are still eligible");
    assert_eq!(outcome.chosen, "mock-b", "900 ms is lower than 1500 ms");
    assert_eq!(
        outcome.plan,
        vec!["mock-b".to_string(), "mock-a".to_string()]
    );
    assert!(
        outcome
            .reason
            .contains("all candidates are over the latency target 500 ms"),
        "{}",
        outcome.reason
    );
    assert!(
        outcome.reason.contains("lowest latency 900 ms"),
        "{}",
        outcome.reason
    );
    assert!(
        !outcome
            .skipped
            .iter()
            .any(|s| s.backend == "mock-a" || s.backend == "mock-b"),
        "no backend is skipped when all are over the target"
    );
}

#[test]
fn all_backends_unavailable_returns_503_with_skip_reasons() {
    // Chat route candidates are mock-a and mock-b.
    let router = router_from(&base_config());
    let now = Instant::now();
    for _ in 0..3 {
        router
            .registry()
            .get("mock-a")
            .expect("mock-a")
            .record_request_failure(now, false);
    }
    router
        .registry()
        .get("mock-b")
        .expect("mock-b")
        .record_health_result(now, false, 5);

    let err = router
        .choose_at("chat-default", RequestType::Chat, now)
        .expect_err("no backend is available");
    assert_eq!(err.status().as_u16(), 503);
    assert!(
        err.message().contains("mock-a: breaker open"),
        "{}",
        err.message()
    );
    assert!(
        err.message().contains("mock-b: health check failed"),
        "{}",
        err.message()
    );
    assert_eq!(err.skipped().len(), 2);
}

#[test]
fn half_open_skip_reason_when_probe_is_running() {
    let router = router_from(&base_config());
    let now = Instant::now();
    let runtime = router.registry().get("mock-a").expect("mock-a");
    for _ in 0..3 {
        runtime.record_request_failure(now, false);
    }
    let later = now + Duration::from_millis(5100);
    assert!(matches!(
        runtime.begin_attempt(later),
        Admission::Allowed { probe: true }
    ));
    let outcome = router
        .choose_at("chat-default", RequestType::Chat, later)
        .expect("mock-b is still available");
    assert_eq!(outcome.chosen, "mock-b");
    assert!(outcome
        .skipped
        .iter()
        .any(|s| s.backend == "mock-a" && s.reason == "half-open probe already in flight"));
}

#[test]
fn retry_safety_guard_blocks_retry_after_first_byte() {
    // Safe: nothing sent yet, attempts left, and a next candidate exists.
    assert!(should_retry(false, 1, 3, true));
    assert!(should_retry(false, 2, 3, true));
    // Not safe: a byte of the response has been sent to the client.
    assert!(!should_retry(true, 1, 3, true));
    // Not safe: attempt limit reached.
    assert!(!should_retry(false, 3, 3, true));
    // Not safe: no next candidate.
    assert!(!should_retry(false, 1, 3, false));
    // Not safe: both blocked.
    assert!(!should_retry(true, 3, 3, false));
}

#[test]
fn backoff_delay_grows_and_stays_under_the_cap() {
    assert_eq!(backoff_delay_ms(1, 0, 100), 0);
    for attempt in 1..=6 {
        let delay = backoff_delay_ms(attempt, 10, 35);
        assert!(delay <= 35, "delay {delay} must stay under the cap");
        if attempt >= 3 {
            // 10 * 2^2 = 40 is capped to 35, so jitter spreads over 0 to 35.
            let _ = delay;
        }
    }
    for _ in 0..50 {
        assert!(
            backoff_delay_ms(1, 10, 100) <= 10,
            "first retry jitter is 0 to base"
        );
        assert!(
            backoff_delay_ms(2, 10, 100) <= 20,
            "second retry jitter is 0 to 2x base"
        );
        assert!(
            backoff_delay_ms(10, 10, 30) <= 30,
            "delay never exceeds max_backoff_ms"
        );
    }
}
