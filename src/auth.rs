use std::collections::{HashMap, HashSet};

use crate::config::{Config, ConfigError};

/// One API key with a short name. Keys come from an environment variable, never from the config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub key: String,
    pub name: String,
}

/// Runtime secrets resolved from the environment at start.
#[derive(Debug, Clone)]
pub struct RuntimeAuth {
    pub api_keys: Vec<ApiKey>,
    /// Admin password from the environment variable named in the config.
    /// None when the variable is missing or shorter than 8 characters.
    pub admin_password: Option<String>,
    /// Backend API keys from `ROUTER_KEY_<BACKEND_NAME>` environment variables.
    pub backend_keys: HashMap<String, String>,
}

impl RuntimeAuth {
    pub fn find_key(&self, key: &str) -> Option<&ApiKey> {
        self.api_keys.iter().find(|k| k.key == key)
    }

    /// Why the admin login is disabled, if it is. The admin page and its API
    /// answer 503 with this message when the admin password is missing.
    pub fn admin_disabled_reason(&self, admin_password_env: &str) -> Option<String> {
        if self.admin_password.is_some() {
            None
        } else {
            Some(format!(
                "admin is disabled: environment variable `{admin_password_env}` is not set or is shorter than 8 characters"
            ))
        }
    }
}

/// Environment variable name for one backend API key: `ROUTER_KEY_<NAME>`,
/// upper case, with `-` changed to `_`.
pub fn backend_key_env_name(backend_name: &str) -> String {
    let mut name = String::from("ROUTER_KEY_");
    for c in backend_name.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    name
}

/// Read backend API keys for every backend named in the config.
/// A backend with no value gets no Authorization header.
pub fn resolve_backend_keys(config: &Config) -> HashMap<String, String> {
    let mut keys = HashMap::new();
    for backend in &config.backends {
        let var = backend_key_env_name(&backend.name);
        if let Ok(value) = std::env::var(var) {
            let value = value.trim().to_string();
            if !value.is_empty() {
                keys.insert(backend.name.clone(), value);
            }
        }
    }
    keys
}

/// Parse `KEY:NAME,KEY:NAME` pairs from the API keys environment variable.
pub fn parse_api_keys(raw: &str) -> Result<Vec<ApiKey>, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError(
            "auth.api_keys_env: at least one KEY:NAME pair is required".to_string(),
        ));
    }
    let mut keys = HashSet::new();
    let mut names = HashSet::new();
    let mut out = Vec::new();
    for (i, entry) in trimmed.split(',').enumerate() {
        let entry = entry.trim();
        let Some((key, name)) = entry.split_once(':') else {
            return Err(ConfigError(format!(
                "auth.api_keys_env: entry {} `{entry}` must use the KEY:NAME format",
                i + 1
            )));
        };
        let key = key.trim();
        let name = name.trim();
        if key.len() < 8 {
            return Err(ConfigError(format!(
                "auth.api_keys_env: key for `{name}` must be at least 8 characters"
            )));
        }
        if name.is_empty() {
            return Err(ConfigError(format!(
                "auth.api_keys_env: entry {} has an empty key name",
                i + 1
            )));
        }
        if !keys.insert(key.to_string()) {
            return Err(ConfigError(format!(
                "auth.api_keys_env: duplicate key for `{name}`"
            )));
        }
        if !names.insert(name.to_string()) {
            return Err(ConfigError(format!(
                "auth.api_keys_env: duplicate key name `{name}`"
            )));
        }
        out.push(ApiKey {
            key: key.to_string(),
            name: name.to_string(),
        });
    }
    Ok(out)
}

/// Read the secrets named by the config from the process environment.
/// API keys are required. A missing admin password does not stop the gateway:
/// the admin page is disabled and says why.
pub fn resolve_env(config: &Config) -> Result<RuntimeAuth, ConfigError> {
    let keys_var = &config.auth.api_keys_env;
    let raw_keys = std::env::var(keys_var).map_err(|_| {
        ConfigError(format!(
            "auth.api_keys_env: environment variable `{keys_var}` is not set"
        ))
    })?;
    let api_keys = parse_api_keys(&raw_keys)?;

    let password_var = &config.server.admin_password_env;
    let admin_password = match std::env::var(password_var) {
        Ok(value) if value.len() >= 8 => Some(value),
        _ => None,
    };
    let backend_keys = resolve_backend_keys(config);

    Ok(RuntimeAuth {
        api_keys,
        admin_password,
        backend_keys,
    })
}
