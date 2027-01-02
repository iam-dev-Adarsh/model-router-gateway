use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

/// A config load or validation error.
/// The message always names the field and the key path that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "config error: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub limits: LimitsConfig,
    pub timeouts: TimeoutsConfig,
    pub retry: RetryConfig,
    pub routing: RoutingConfig,
    pub rate_limits: RateLimitsConfig,
    pub backends: Vec<BackendConfig>,
    pub aliases: Vec<AliasConfig>,
    pub routes: Vec<RouteConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub admin_user: String,
    pub admin_password_env: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    pub api_keys_env: String,
    /// Per key name priority from 0 to 9. Higher runs first. Keys not listed use `limits.default_priority`.
    #[serde(default)]
    pub key_priorities: HashMap<String, u8>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    pub queue_size: u32,
    pub queue_timeout_ms: u64,
    pub default_priority: u8,
    /// Maximum number of chat requests running at the same time. Extra requests wait in the queue.
    pub max_concurrent: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeoutsConfig {
    pub backend_timeout_ms: u64,
    pub connect_timeout_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryConfig {
    pub max_attempts: u32,
    pub base_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingConfig {
    pub long_context_tokens: u32,
}

/// Per key usage limits. Values here are the defaults for every key;
/// `keys` holds optional overrides per key name.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitsConfig {
    pub requests_per_minute: u32,
    pub tokens_per_minute: u64,
    pub daily_token_quota: u64,
    #[serde(default)]
    pub keys: HashMap<String, KeyLimitOverride>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyLimitOverride {
    pub requests_per_minute: Option<u32>,
    pub tokens_per_minute: Option<u64>,
    pub daily_token_quota: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendConfig {
    pub name: String,
    pub url: String,
    pub weight: u32,
    pub cost_per_1k_tokens: f64,
    pub health_path: String,
    pub health_interval_ms: u64,
    pub health_timeout_ms: u64,
    pub max_failures: u32,
    pub open_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliasConfig {
    pub name: String,
    pub backends: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteConfig {
    pub alias: String,
    pub request_type: RequestType,
    pub max_cost_per_1k_tokens: f64,
    pub latency_target_ms: u64,
    #[serde(default)]
    pub weights: HashMap<String, u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    Chat,
    LongContext,
    ToolUse,
}

impl RequestType {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestType::Chat => "chat",
            RequestType::LongContext => "long_context",
            RequestType::ToolUse => "tool_use",
        }
    }
}

impl<'de> Deserialize<'de> for RequestType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        match raw.as_str() {
            "chat" => Ok(RequestType::Chat),
            "long_context" => Ok(RequestType::LongContext),
            "tool_use" => Ok(RequestType::ToolUse),
            other => Err(serde::de::Error::custom(format!(
                "request_type: unknown value `{other}` (expected chat, long_context or tool_use)"
            ))),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError(format!("cannot read {}: {e}", path.display())))?;
        Config::parse(&text)
    }

    /// Parse TOML text and run every field rule.
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let config: Config =
            toml::from_str(text).map_err(|e| ConfigError(e.to_string().trim().to_string()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_inner().map_err(ConfigError)
    }

    fn validate_inner(&self) -> Result<(), String> {
        // [server]
        if self.server.host.parse::<std::net::IpAddr>().is_err() {
            return Err(format!(
                "server.host: `{}` must be an IP address such as 127.0.0.1 or 0.0.0.0",
                self.server.host
            ));
        }
        check_range("server.port", u64::from(self.server.port), 1, 65_535)?;
        if self.server.admin_user.trim().is_empty() {
            return Err("server.admin_user: must not be empty".to_string());
        }
        check_env_name("server.admin_password_env", &self.server.admin_password_env)?;

        // [auth]
        check_env_name("auth.api_keys_env", &self.auth.api_keys_env)?;
        for (name, priority) in &self.auth.key_priorities {
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
            {
                return Err(format!(
                    "auth.key_priorities: key name `{name}` must use only a-z, 0-9, - and _"
                ));
            }
            check_range(
                &format!("auth.key_priorities.{name}"),
                u64::from(*priority),
                0,
                9,
            )?;
        }

        // [limits]
        check_range(
            "limits.queue_size",
            u64::from(self.limits.queue_size),
            1,
            100_000,
        )?;
        check_range(
            "limits.queue_timeout_ms",
            self.limits.queue_timeout_ms,
            1,
            600_000,
        )?;
        check_range(
            "limits.default_priority",
            u64::from(self.limits.default_priority),
            0,
            9,
        )?;
        check_range(
            "limits.max_concurrent",
            u64::from(self.limits.max_concurrent),
            1,
            100_000,
        )?;

        // [timeouts]
        check_range(
            "timeouts.backend_timeout_ms",
            self.timeouts.backend_timeout_ms,
            100,
            600_000,
        )?;
        check_range(
            "timeouts.connect_timeout_ms",
            self.timeouts.connect_timeout_ms,
            10,
            60_000,
        )?;
        if self.timeouts.connect_timeout_ms > self.timeouts.backend_timeout_ms {
            return Err(format!(
                "timeouts.connect_timeout_ms: must not be greater than timeouts.backend_timeout_ms ({} > {})",
                self.timeouts.connect_timeout_ms, self.timeouts.backend_timeout_ms
            ));
        }

        // [retry]
        check_range(
            "retry.max_attempts",
            u64::from(self.retry.max_attempts),
            1,
            5,
        )?;
        check_range(
            "retry.base_backoff_ms",
            self.retry.base_backoff_ms,
            0,
            5_000,
        )?;
        check_range("retry.max_backoff_ms", self.retry.max_backoff_ms, 0, 30_000)?;
        if self.retry.base_backoff_ms > self.retry.max_backoff_ms {
            return Err(format!(
                "retry.base_backoff_ms: must not be greater than retry.max_backoff_ms ({} > {})",
                self.retry.base_backoff_ms, self.retry.max_backoff_ms
            ));
        }

        // [routing]
        check_range(
            "routing.long_context_tokens",
            u64::from(self.routing.long_context_tokens),
            1,
            10_000_000,
        )?;

        // [rate_limits]
        check_range(
            "rate_limits.requests_per_minute",
            u64::from(self.rate_limits.requests_per_minute),
            1,
            1_000_000,
        )?;
        check_range(
            "rate_limits.tokens_per_minute",
            self.rate_limits.tokens_per_minute,
            1,
            1_000_000_000,
        )?;
        check_range(
            "rate_limits.daily_token_quota",
            self.rate_limits.daily_token_quota,
            1,
            1_000_000_000_000,
        )?;
        for (name, limits) in &self.rate_limits.keys {
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
            {
                return Err(format!(
                    "rate_limits.keys: key name `{name}` must use only a-z, 0-9, - and _"
                ));
            }
            if let Some(value) = limits.requests_per_minute {
                check_range(
                    &format!("rate_limits.keys.{name}.requests_per_minute"),
                    u64::from(value),
                    1,
                    1_000_000,
                )?;
            }
            if let Some(value) = limits.tokens_per_minute {
                check_range(
                    &format!("rate_limits.keys.{name}.tokens_per_minute"),
                    value,
                    1,
                    1_000_000_000,
                )?;
            }
            if let Some(value) = limits.daily_token_quota {
                check_range(
                    &format!("rate_limits.keys.{name}.daily_token_quota"),
                    value,
                    1,
                    1_000_000_000_000,
                )?;
            }
        }

        // [[backends]]
        if self.backends.is_empty() {
            return Err("backends: at least one [[backends]] entry is required".to_string());
        }
        let mut backend_names = HashSet::new();
        for (i, backend) in self.backends.iter().enumerate() {
            let path = format!("backends[{i}]");
            if backend.name.is_empty() {
                return Err(format!("{path}.name: must not be empty"));
            }
            if !backend
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
            {
                return Err(format!(
                    "{path}.name: `{}` must use only a-z, 0-9, - and _",
                    backend.name
                ));
            }
            if !backend_names.insert(backend.name.clone()) {
                return Err(format!(
                    "{path}.name: `{}` is used by another backend",
                    backend.name
                ));
            }
            let url_ok = reqwest::Url::parse(&backend.url)
                .map(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
                .unwrap_or(false);
            if !url_ok {
                return Err(format!(
                    "{path}.url: `{}` must be an http:// or https:// URL with a host",
                    backend.url
                ));
            }
            check_range(
                &format!("{path}.weight"),
                u64::from(backend.weight),
                1,
                1_000,
            )?;
            if !backend.cost_per_1k_tokens.is_finite()
                || backend.cost_per_1k_tokens <= 0.0
                || backend.cost_per_1k_tokens > 1_000.0
            {
                return Err(format!(
                    "{path}.cost_per_1k_tokens: must be greater than 0 and at most 1000, got {}",
                    backend.cost_per_1k_tokens
                ));
            }
            if !backend.health_path.starts_with('/')
                || backend.health_path.contains(char::is_whitespace)
            {
                return Err(format!(
                    "{path}.health_path: `{}` must start with / and contain no spaces",
                    backend.health_path
                ));
            }
            check_range(
                &format!("{path}.health_interval_ms"),
                backend.health_interval_ms,
                100,
                600_000,
            )?;
            check_range(
                &format!("{path}.health_timeout_ms"),
                backend.health_timeout_ms,
                10,
                60_000,
            )?;
            check_range(
                &format!("{path}.max_failures"),
                u64::from(backend.max_failures),
                1,
                100,
            )?;
            check_range(&format!("{path}.open_ms"), backend.open_ms, 100, 600_000)?;
        }

        // [[aliases]]
        if self.aliases.is_empty() {
            return Err("aliases: at least one [[aliases]] entry is required".to_string());
        }
        let mut alias_backends: HashMap<&str, &Vec<String>> = HashMap::new();
        for (i, alias) in self.aliases.iter().enumerate() {
            let path = format!("aliases[{i}]");
            if alias.name.is_empty() {
                return Err(format!("{path}.name: must not be empty"));
            }
            if alias_backends.contains_key(alias.name.as_str()) {
                return Err(format!(
                    "{path}.name: alias `{}` is defined more than once",
                    alias.name
                ));
            }
            if alias.backends.is_empty() {
                return Err(format!(
                    "{path}.backends: alias `{}` must list at least one backend",
                    alias.name
                ));
            }
            let mut seen = HashSet::new();
            for (j, name) in alias.backends.iter().enumerate() {
                if !backend_names.contains(name) {
                    return Err(format!(
                        "{path}.backends[{j}]: backend `{name}` is not defined in [[backends]]"
                    ));
                }
                if !seen.insert(name.as_str()) {
                    return Err(format!(
                        "{path}.backends[{j}]: backend `{name}` is listed more than once"
                    ));
                }
            }
            alias_backends.insert(alias.name.as_str(), &alias.backends);
        }

        // [[routes]]
        if self.routes.is_empty() {
            return Err("routes: at least one [[routes]] entry is required".to_string());
        }
        let mut route_keys: HashSet<(&str, RequestType)> = HashSet::new();
        let mut aliases_with_chat: HashSet<&str> = HashSet::new();
        for (i, route) in self.routes.iter().enumerate() {
            let path = format!("routes[{i}]");
            let Some(members) = alias_backends.get(route.alias.as_str()) else {
                return Err(format!(
                    "{path}.alias: alias `{}` is not defined in [[aliases]]",
                    route.alias
                ));
            };
            if !route_keys.insert((route.alias.as_str(), route.request_type)) {
                return Err(format!(
                    "{path}: duplicate route for alias `{}` and request_type `{}`",
                    route.alias,
                    route.request_type.as_str()
                ));
            }
            if !route.max_cost_per_1k_tokens.is_finite()
                || route.max_cost_per_1k_tokens <= 0.0
                || route.max_cost_per_1k_tokens > 1_000.0
            {
                return Err(format!(
                    "{path}.max_cost_per_1k_tokens: must be greater than 0 and at most 1000, got {}",
                    route.max_cost_per_1k_tokens
                ));
            }
            check_range(
                &format!("{path}.latency_target_ms"),
                route.latency_target_ms,
                1,
                600_000,
            )?;
            for (name, weight) in &route.weights {
                let field = format!("{path}.weights.{name}");
                if !members.contains(name) {
                    return Err(format!(
                        "{field}: backend `{name}` is not in alias `{}`",
                        route.alias
                    ));
                }
                check_range(&field, u64::from(*weight), 1, 1_000)?;
            }
            if route.request_type == RequestType::Chat {
                aliases_with_chat.insert(route.alias.as_str());
            }
        }
        for alias in &self.aliases {
            if !aliases_with_chat.contains(alias.name.as_str()) {
                return Err(format!(
                    "routes: alias `{}` has no route with request_type `chat`",
                    alias.name
                ));
            }
        }

        Ok(())
    }
}

fn check_range(field: &str, value: u64, min: u64, max: u64) -> Result<(), String> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "{field}: must be between {min} and {max}, got {value}"
        ))
    }
}

fn check_env_name(field: &str, value: &str) -> Result<(), String> {
    let valid_start = value
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_');
    let valid_rest = value
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if valid_start && valid_rest {
        Ok(())
    } else {
        Err(format!(
            "{field}: `{value}` must be an environment variable name (upper case A-Z, 0-9 and _)"
        ))
    }
}
