use std::collections::HashSet;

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
    pub admin_password: String,
}

impl RuntimeAuth {
    pub fn find_key(&self, key: &str) -> Option<&ApiKey> {
        self.api_keys.iter().find(|k| k.key == key)
    }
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
pub fn resolve_env(config: &Config) -> Result<RuntimeAuth, ConfigError> {
    let keys_var = &config.auth.api_keys_env;
    let raw_keys = std::env::var(keys_var).map_err(|_| {
        ConfigError(format!(
            "auth.api_keys_env: environment variable `{keys_var}` is not set"
        ))
    })?;
    let api_keys = parse_api_keys(&raw_keys)?;

    let password_var = &config.server.admin_password_env;
    let admin_password = std::env::var(password_var).map_err(|_| {
        ConfigError(format!(
            "server.admin_password_env: environment variable `{password_var}` is not set"
        ))
    })?;
    if admin_password.len() < 8 {
        return Err(ConfigError(format!(
            "server.admin_password_env: environment variable `{password_var}` must be at least 8 characters"
        )));
    }

    Ok(RuntimeAuth {
        api_keys,
        admin_password,
    })
}
