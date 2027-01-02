mod common;

use common::{base_config, with_route};
use model_router_gateway::config::Config;

fn expect_rejected(text: &str, needles: &[&str]) {
    let result = Config::parse(text);
    let Err(err) = result else {
        panic!("config was accepted but should be rejected");
    };
    let message = err.to_string();
    for needle in needles {
        assert!(
            message.contains(needle),
            "error message should contain `{needle}`, got: {message}"
        );
    }
}

/// Replace exactly one part of the base config, then expect a rejection.
fn expect_bad(old: &str, new: &str, needles: &[&str]) {
    let base = base_config();
    assert!(base.contains(old), "base config does not contain `{old}`");
    expect_rejected(&base.replacen(old, new, 1), needles);
}

#[test]
fn base_config_is_valid() {
    let config = Config::parse(&base_config()).expect("base config must be valid");
    assert_eq!(config.backends.len(), 2);
    assert_eq!(config.aliases.len(), 1);
    assert_eq!(config.routes.len(), 1);
}

#[test]
fn sample_config_file_is_valid() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/router.toml");
    let config = Config::load(&path).expect("config/router.toml must be valid");
    assert_eq!(config.backends.len(), 3);
    assert_eq!(config.aliases[0].name, "chat-default");
    assert_eq!(config.routes.len(), 3);
}

#[test]
fn rejects_bad_server_port() {
    expect_bad("port = 8080", "port = 0", &["server.port", "1 and 65535"]);
}

#[test]
fn rejects_bad_server_host() {
    expect_bad(
        "host = \"127.0.0.1\"",
        "host = \"not-an-ip\"",
        &["server.host", "IP address"],
    );
}

#[test]
fn rejects_empty_admin_user() {
    expect_bad(
        "admin_user = \"admin\"",
        "admin_user = \"\"",
        &["server.admin_user", "empty"],
    );
}

#[test]
fn rejects_bad_admin_password_env() {
    expect_bad(
        "admin_password_env = \"ROUTER_ADMIN_PASSWORD\"",
        "admin_password_env = \"not a var\"",
        &["server.admin_password_env", "environment variable"],
    );
}

#[test]
fn rejects_bad_api_keys_env() {
    expect_bad(
        "api_keys_env = \"ROUTER_API_KEYS\"",
        "api_keys_env = \"lower_case\"",
        &["auth.api_keys_env", "environment variable"],
    );
}

#[test]
fn rejects_bad_queue_size() {
    expect_bad(
        "queue_size = 64",
        "queue_size = 0",
        &["limits.queue_size", "1 and 100000"],
    );
}

#[test]
fn rejects_bad_queue_timeout_ms() {
    expect_bad(
        "queue_timeout_ms = 2000",
        "queue_timeout_ms = 0",
        &["limits.queue_timeout_ms", "1 and 600000"],
    );
}

#[test]
fn rejects_bad_default_priority() {
    expect_bad(
        "default_priority = 3",
        "default_priority = 10",
        &["limits.default_priority", "0 and 9"],
    );
}

#[test]
fn rejects_bad_max_concurrent() {
    expect_bad(
        "max_concurrent = 8",
        "max_concurrent = 0",
        &["limits.max_concurrent", "1 and 100000"],
    );
}

#[test]
fn rejects_bad_key_priority() {
    expect_bad(
        "key_priorities = { dev = 5, batch = 1 }",
        "key_priorities = { dev = 10, batch = 1 }",
        &["auth.key_priorities.dev", "0 and 9"],
    );
}

#[test]
fn rejects_bad_key_priority_name() {
    expect_bad(
        "key_priorities = { dev = 5, batch = 1 }",
        "key_priorities = { \"Bad Name\" = 5 }",
        &["auth.key_priorities", "key name", "Bad Name"],
    );
}

#[test]
fn rejects_bad_backend_timeout_ms() {
    expect_bad(
        "backend_timeout_ms = 30000",
        "backend_timeout_ms = 50",
        &["timeouts.backend_timeout_ms", "100 and 600000"],
    );
}

#[test]
fn rejects_bad_connect_timeout_ms() {
    expect_bad(
        "connect_timeout_ms = 2000",
        "connect_timeout_ms = 0",
        &["timeouts.connect_timeout_ms", "10 and 60000"],
    );
}

#[test]
fn rejects_connect_timeout_above_backend_timeout() {
    expect_bad(
        "backend_timeout_ms = 30000",
        "backend_timeout_ms = 1000",
        &[
            "timeouts.connect_timeout_ms",
            "timeouts.backend_timeout_ms",
            "2000 > 1000",
        ],
    );
}

#[test]
fn rejects_bad_retry_max_attempts() {
    expect_bad(
        "max_attempts = 2",
        "max_attempts = 0",
        &["retry.max_attempts", "1 and 5"],
    );
}

#[test]
fn rejects_bad_retry_base_backoff_ms() {
    expect_bad(
        "base_backoff_ms = 100",
        "base_backoff_ms = 6000",
        &["retry.base_backoff_ms", "0 and 5000"],
    );
}

#[test]
fn rejects_bad_retry_max_backoff_ms() {
    expect_bad(
        "max_backoff_ms = 1000",
        "max_backoff_ms = 40000",
        &["retry.max_backoff_ms", "0 and 30000"],
    );
}

#[test]
fn rejects_base_backoff_above_max_backoff() {
    expect_bad(
        "base_backoff_ms = 100",
        "base_backoff_ms = 2000",
        &[
            "retry.base_backoff_ms",
            "retry.max_backoff_ms",
            "2000 > 1000",
        ],
    );
}

#[test]
fn rejects_bad_long_context_tokens() {
    expect_bad(
        "long_context_tokens = 4000",
        "long_context_tokens = 0",
        &["routing.long_context_tokens", "1 and 10000000"],
    );
}

#[test]
fn rejects_bad_backend_name() {
    expect_bad(
        "name = \"mock-a\"",
        "name = \"Mock A\"",
        &["backends[0].name", "Mock A"],
    );
}

#[test]
fn rejects_duplicate_backend_name() {
    expect_bad(
        "name = \"mock-b\"",
        "name = \"mock-a\"",
        &["backends[1].name", "mock-a", "another backend"],
    );
}

#[test]
fn rejects_bad_backend_url() {
    expect_bad(
        "url = \"http://127.0.0.1:9001\"",
        "url = \"ftp://127.0.0.1:9001\"",
        &["backends[0].url", "ftp://127.0.0.1:9001"],
    );
}

#[test]
fn rejects_bad_backend_weight() {
    expect_bad(
        "weight = 3",
        "weight = 0",
        &["backends[0].weight", "1 and 1000"],
    );
}

#[test]
fn rejects_bad_backend_cost() {
    expect_bad(
        "cost_per_1k_tokens = 0.20",
        "cost_per_1k_tokens = 0.0",
        &["backends[0].cost_per_1k_tokens", "greater than 0"],
    );
}

#[test]
fn rejects_bad_backend_health_path() {
    expect_bad(
        "health_path = \"/health\"",
        "health_path = \"health\"",
        &["backends[0].health_path", "must start with /"],
    );
}

#[test]
fn rejects_bad_backend_health_interval() {
    expect_bad(
        "health_interval_ms = 2000",
        "health_interval_ms = 50",
        &["backends[0].health_interval_ms", "100 and 600000"],
    );
}

#[test]
fn rejects_bad_backend_health_timeout() {
    expect_bad(
        "health_timeout_ms = 1000",
        "health_timeout_ms = 0",
        &["backends[0].health_timeout_ms", "10 and 60000"],
    );
}

#[test]
fn rejects_bad_backend_max_failures() {
    expect_bad(
        "max_failures = 3",
        "max_failures = 0",
        &["backends[0].max_failures", "1 and 100"],
    );
}

#[test]
fn rejects_bad_backend_open_ms() {
    expect_bad(
        "open_ms = 5000",
        "open_ms = 50",
        &["backends[0].open_ms", "100 and 600000"],
    );
}

#[test]
fn rejects_empty_backends() {
    let text = base_config().replace("backends = [\"mock-a\", \"mock-b\"]", "backends = []");
    expect_rejected(&text, &["aliases[0].backends", "at least one backend"]);
}

#[test]
fn rejects_alias_with_unknown_backend() {
    expect_bad(
        "backends = [\"mock-a\", \"mock-b\"]",
        "backends = [\"mock-a\", \"ghost\"]",
        &["aliases[0].backends[1]", "ghost"],
    );
}

#[test]
fn rejects_alias_with_duplicate_backend() {
    expect_bad(
        "backends = [\"mock-a\", \"mock-b\"]",
        "backends = [\"mock-a\", \"mock-a\"]",
        &["aliases[0].backends[1]", "more than once"],
    );
}

#[test]
fn rejects_route_with_unknown_alias() {
    expect_bad(
        "alias = \"chat-default\"",
        "alias = \"ghost\"",
        &["routes[0].alias", "ghost"],
    );
}

#[test]
fn rejects_bad_route_request_type() {
    expect_bad(
        "request_type = \"chat\"",
        "request_type = \"summarize\"",
        &["request_type", "summarize", "line"],
    );
}

#[test]
fn rejects_bad_route_cost_ceiling() {
    expect_bad(
        "max_cost_per_1k_tokens = 1.00",
        "max_cost_per_1k_tokens = 0.0",
        &["routes[0].max_cost_per_1k_tokens", "greater than 0"],
    );
}

#[test]
fn rejects_bad_route_latency_target() {
    expect_bad(
        "latency_target_ms = 2000",
        "latency_target_ms = 0",
        &["routes[0].latency_target_ms", "1 and 600000"],
    );
}

#[test]
fn rejects_bad_route_weight_value() {
    expect_bad(
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
        "weights = { \"mock-a\" = 3, \"mock-b\" = 0 }",
        &["routes[0].weights.mock-b", "1 and 1000"],
    );
}

#[test]
fn rejects_route_weight_outside_alias() {
    expect_bad(
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2, \"ghost\" = 1 }",
        &["routes[0].weights.ghost", "not in alias", "chat-default"],
    );
}

#[test]
fn rejects_alias_without_chat_route() {
    expect_bad(
        "request_type = \"chat\"",
        "request_type = \"tool_use\"",
        &["routes", "chat-default", "request_type `chat`"],
    );
}

#[test]
fn rejects_duplicate_route() {
    let text = format!(
        "{}\n[[routes]]\nalias = \"chat-default\"\nrequest_type = \"chat\"\nmax_cost_per_1k_tokens = 1.00\nlatency_target_ms = 2000\nweights = {{ \"mock-a\" = 1 }}\n",
        base_config()
    );
    expect_rejected(&text, &["routes[1]", "duplicate route", "chat-default"]);
}

#[test]
fn rejects_duplicate_alias_name() {
    let text = format!(
        "{}\n[[aliases]]\nname = \"chat-default\"\nbackends = [\"mock-a\"]\n",
        base_config()
    );
    expect_rejected(
        &text,
        &["aliases[1].name", "chat-default", "more than once"],
    );
}

#[test]
fn rejects_config_without_backends() {
    let text = r#"
backends = []
aliases = []
routes = []

[server]
host = "127.0.0.1"
port = 8080
admin_user = "admin"
admin_password_env = "ROUTER_ADMIN_PASSWORD"

[auth]
api_keys_env = "ROUTER_API_KEYS"

[limits]
queue_size = 64
queue_timeout_ms = 2000
default_priority = 3
max_concurrent = 8

[timeouts]
backend_timeout_ms = 30000
connect_timeout_ms = 2000

[retry]
max_attempts = 2
base_backoff_ms = 100
max_backoff_ms = 1000

[routing]
long_context_tokens = 4000

[rate_limits]
requests_per_minute = 60
tokens_per_minute = 60000
daily_token_quota = 500000
"#;
    expect_rejected(text, &["backends: at least one"]);
}

#[test]
fn sample_config_file_is_valid_docker_variant() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/router.docker.toml");
    let config = Config::load(&path).expect("config/router.docker.toml must be valid");
    assert_eq!(config.backends.len(), 3);
    assert_eq!(config.server.host, "0.0.0.0");
    assert_eq!(config.backends[0].url, "http://mock-a:9001");
    assert_eq!(
        config
            .rate_limits
            .keys
            .get("batch")
            .and_then(|k| k.requests_per_minute),
        Some(10)
    );
}

#[test]
fn sample_config_rate_limits_are_loaded() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/router.toml");
    let config = Config::load(&path).expect("config/router.toml must be valid");
    assert_eq!(config.rate_limits.requests_per_minute, 60);
    assert_eq!(config.rate_limits.tokens_per_minute, 60000);
    assert_eq!(config.rate_limits.daily_token_quota, 500000);
    let dev = config.rate_limits.keys.get("dev").expect("dev override");
    assert_eq!(dev.requests_per_minute, Some(120));
    assert_eq!(dev.tokens_per_minute, Some(120000));
    assert_eq!(dev.daily_token_quota, Some(1000000));
    let batch = config
        .rate_limits
        .keys
        .get("batch")
        .expect("batch override");
    assert_eq!(batch.requests_per_minute, Some(10));
    assert_eq!(batch.tokens_per_minute, Some(5000));
    assert_eq!(batch.daily_token_quota, Some(20000));
}

#[test]
fn rejects_bad_rate_limit_requests_per_minute() {
    expect_bad(
        "requests_per_minute = 60",
        "requests_per_minute = 0",
        &["rate_limits.requests_per_minute", "1 and 1000000"],
    );
}

#[test]
fn rejects_bad_rate_limit_tokens_per_minute() {
    expect_bad(
        "tokens_per_minute = 60000",
        "tokens_per_minute = 0",
        &["rate_limits.tokens_per_minute", "1 and 1000000000"],
    );
}

#[test]
fn rejects_bad_rate_limit_daily_quota() {
    expect_bad(
        "daily_token_quota = 500000",
        "daily_token_quota = 0",
        &["rate_limits.daily_token_quota", "1 and 1000000000000"],
    );
}

#[test]
fn rejects_bad_rate_limit_override_value() {
    expect_bad(
        "requests_per_minute = 120",
        "requests_per_minute = 0",
        &["rate_limits.keys.dev.requests_per_minute", "1 and 1000000"],
    );
}

#[test]
fn rejects_bad_rate_limit_override_key_name() {
    expect_bad(
        "[rate_limits.keys.dev]",
        "[rate_limits.keys.\"Bad Name\"]",
        &["rate_limits.keys", "key name", "Bad Name"],
    );
}

#[test]
fn rejects_unknown_field_with_line() {
    expect_bad("port = 8080", "prot = 8080", &["prot", "line"]);
}

#[test]
fn rejects_missing_field_with_line() {
    expect_bad("port = 8080\n", "", &["missing field `port`", "line"]);
}

#[test]
fn valid_config_with_extra_route_for_tool_use() {
    let text = with_route("tool_use", "chat-default", "\"mock-b\" = 1");
    let config = Config::parse(&text).expect("extra route must be valid");
    assert_eq!(config.routes.len(), 2);
}
