use std::collections::HashMap;
use std::sync::Mutex;

use axum::http::StatusCode;
use serde_json::Value;

use crate::config::{BackendConfig, Config, RequestType, RouteConfig};
use crate::decision::Candidate;

/// Result of a routing choice.
#[derive(Debug, Clone)]
pub struct RouteOutcome {
    /// Request type seen on the wire.
    pub request_type: RequestType,
    /// Route that was used (may differ when a fallback route is used).
    pub route_type: RequestType,
    pub fallback_route: bool,
    pub candidates: Vec<Candidate>,
    pub chosen: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub enum RouteError {
    UnknownModel(String),
    NoCandidate(String),
}

impl RouteError {
    pub fn status(&self) -> StatusCode {
        match self {
            RouteError::UnknownModel(_) => StatusCode::NOT_FOUND,
            RouteError::NoCandidate(_) => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            RouteError::UnknownModel(message) => message,
            RouteError::NoCandidate(message) => message,
        }
    }
}

struct Table {
    candidates: Vec<Candidate>,
    current: Vec<i64>,
    total_weight: i64,
    max_cost_per_1k_tokens: f64,
}

/// Builds the candidate list for a route: alias backends that fit the cost ceiling.
/// When the route sets `weights`, only the listed backends take part, with those weights.
/// When `weights` is empty, every alias backend takes part with its own `weight`.
pub fn build_candidates(
    route: &RouteConfig,
    alias_backends: &[String],
    backends: &HashMap<String, BackendConfig>,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    for name in alias_backends {
        let Some(backend) = backends.get(name) else {
            continue;
        };
        if backend.cost_per_1k_tokens > route.max_cost_per_1k_tokens {
            continue;
        }
        let weight = if route.weights.is_empty() {
            backend.weight
        } else {
            match route.weights.get(name) {
                Some(weight) => *weight,
                None => continue,
            }
        };
        candidates.push(Candidate {
            backend: name.clone(),
            weight,
        });
    }
    candidates
}

/// Deterministic smooth weighted round robin across the route candidates.
pub struct Router {
    aliases: HashMap<String, Vec<String>>,
    tables: Mutex<HashMap<(String, RequestType), Table>>,
}

impl Router {
    pub fn new(config: &Config) -> Router {
        let backends: HashMap<String, BackendConfig> = config
            .backends
            .iter()
            .map(|b| (b.name.clone(), b.clone()))
            .collect();
        let aliases: HashMap<String, Vec<String>> = config
            .aliases
            .iter()
            .map(|a| (a.name.clone(), a.backends.clone()))
            .collect();

        let mut tables = HashMap::new();
        for route in &config.routes {
            let alias_backends = aliases.get(&route.alias).cloned().unwrap_or_default();
            let candidates = build_candidates(route, &alias_backends, &backends);
            let total_weight = candidates.iter().map(|c| i64::from(c.weight)).sum();
            let current = vec![0i64; candidates.len()];
            tables.insert(
                (route.alias.clone(), route.request_type),
                Table {
                    candidates,
                    current,
                    total_weight,
                    max_cost_per_1k_tokens: route.max_cost_per_1k_tokens,
                },
            );
        }

        Router {
            aliases,
            tables: Mutex::new(tables),
        }
    }

    pub fn choose(
        &self,
        alias: &str,
        request_type: RequestType,
    ) -> Result<RouteOutcome, RouteError> {
        if !self.aliases.contains_key(alias) {
            return Err(RouteError::UnknownModel(format!(
                "alias `{alias}` is not configured"
            )));
        }

        let mut tables = self
            .tables
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let exact = (alias.to_string(), request_type);
        let fallback = (alias.to_string(), RequestType::Chat);
        let fallback_route = !tables.contains_key(&exact);
        let key = if fallback_route { fallback } else { exact };

        let Some(table) = tables.get_mut(&key) else {
            return Err(RouteError::NoCandidate(format!(
                "alias `{alias}` has no route for request type `{}`",
                request_type.as_str()
            )));
        };

        if table.candidates.is_empty() {
            return Err(RouteError::NoCandidate(format!(
                "alias `{alias}`: every backend costs more than the ceiling {:.4} per 1k tokens for request type {}",
                table.max_cost_per_1k_tokens,
                key.1.as_str()
            )));
        }

        // Smooth weighted round robin.
        let mut best = 0usize;
        let mut best_value = i64::MIN;
        for (i, candidate) in table.candidates.iter().enumerate() {
            table.current[i] += i64::from(candidate.weight);
            if table.current[i] > best_value {
                best_value = table.current[i];
                best = i;
            }
        }
        table.current[best] -= table.total_weight;

        let chosen = table.candidates[best].backend.clone();
        let weights_text = table
            .candidates
            .iter()
            .map(|c| format!("{}={}", c.backend, c.weight))
            .collect::<Vec<_>>()
            .join(", ");
        let route_note = if fallback_route {
            format!(
                "route={} (fallback because no route for {}), ",
                key.1.as_str(),
                request_type.as_str()
            )
        } else {
            format!("route={}, ", key.1.as_str())
        };
        let reason = format!(
            "{route_note}request_type={}, picked {chosen} by weighted round robin (weights: {weights_text})",
            request_type.as_str()
        );

        Ok(RouteOutcome {
            request_type,
            route_type: key.1,
            fallback_route,
            candidates: table.candidates.clone(),
            chosen,
            reason,
        })
    }
}

/// Rough prompt token count: 4 characters per token plus framing per message.
/// Tools add their JSON size to the prompt.
pub fn estimate_prompt_tokens(body: &Value) -> u32 {
    let mut chars = 0usize;
    if let Some(messages) = body.get("messages").and_then(|m| m.as_array()) {
        for message in messages {
            chars += 4;
            match message.get("content") {
                Some(Value::String(text)) => chars += text.chars().count(),
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                            chars += text.chars().count();
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(tools) = body.get("tools") {
        if !tools.is_null() {
            chars += tools.to_string().chars().count();
        }
    }
    let tokens = chars / 4;
    tokens.max(1) as u32
}

/// Fallback completion token count from a non-stream response body.
pub fn estimate_completion_tokens(body: &Value) -> u32 {
    let mut chars = 0usize;
    if let Some(choices) = body.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            if let Some(text) = choice.pointer("/message/content").and_then(|c| c.as_str()) {
                chars += text.chars().count();
            }
        }
    }
    ((chars / 4).max(if chars > 0 { 1 } else { 0 })) as u32
}

/// Pick the request type: tool use first, then long context, then chat.
pub fn classify_request(body: &Value, long_context_tokens: u32) -> RequestType {
    let has_tools = body
        .get("tools")
        .and_then(|t| t.as_array())
        .is_some_and(|t| !t.is_empty());
    if has_tools {
        return RequestType::ToolUse;
    }
    if estimate_prompt_tokens(body) > long_context_tokens {
        return RequestType::LongContext;
    }
    RequestType::Chat
}
