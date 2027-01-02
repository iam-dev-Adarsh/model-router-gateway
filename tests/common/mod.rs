#![allow(dead_code)]

/// Valid sample config used as the base for config and routing tests.
pub fn base_config() -> String {
    r#"
[server]
host = "127.0.0.1"
port = 8080
admin_user = "admin"
admin_password_env = "ROUTER_ADMIN_PASSWORD"

[auth]
api_keys_env = "ROUTER_API_KEYS"
key_priorities = { dev = 5, batch = 1 }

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

[rate_limits.keys.dev]
requests_per_minute = 120
tokens_per_minute = 120000
daily_token_quota = 1000000

[rate_limits.keys.batch]
requests_per_minute = 10
tokens_per_minute = 5000
daily_token_quota = 20000

[[backends]]
name = "mock-a"
url = "http://127.0.0.1:9001"
weight = 3
cost_per_1k_tokens = 0.20
health_path = "/health"
health_interval_ms = 2000
health_timeout_ms = 1000
max_failures = 3
open_ms = 5000

[[backends]]
name = "mock-b"
url = "http://127.0.0.1:9002"
weight = 2
cost_per_1k_tokens = 0.50
health_path = "/health"
health_interval_ms = 2000
health_timeout_ms = 1000
max_failures = 3
open_ms = 5000

[[aliases]]
name = "chat-default"
backends = ["mock-a", "mock-b"]

[[routes]]
alias = "chat-default"
request_type = "chat"
max_cost_per_1k_tokens = 1.00
latency_target_ms = 2000
weights = { "mock-a" = 3, "mock-b" = 2 }
"#
    .trim_start()
    .to_string()
}

/// Sample config with the three mock backend URLs pointed at test servers.
pub fn sample_config(addrs: &[std::net::SocketAddr; 3]) -> String {
    let text = include_str!("../../config/router.toml");
    text.replace("http://127.0.0.1:9001", &format!("http://{}", addrs[0]))
        .replace("http://127.0.0.1:9002", &format!("http://{}", addrs[1]))
        .replace("http://127.0.0.1:9003", &format!("http://{}", addrs[2]))
}

/// Append one extra [[routes]] block to the base config.
pub fn with_route(request_type: &str, alias: &str, weights: &str) -> String {
    format!(
        "{}\n[[routes]]\nalias = \"{alias}\"\nrequest_type = \"{request_type}\"\nmax_cost_per_1k_tokens = 1.00\nlatency_target_ms = 2000\nweights = {{ {weights} }}\n",
        base_config()
    )
}
