use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::http::StatusCode;
use serde_json::Value;

use crate::config::{BackendConfig, Config, RequestType, RouteConfig};
use crate::decision::{Candidate, SkippedEntry};
use crate::resilience::{skipped, Availability, BackendRegistry};

/// Result of a routing choice.
#[derive(Debug, Clone)]
pub struct RouteOutcome {
    /// Request type seen on the wire.
    pub request_type: RequestType,
    /// Route that was used (may differ when a fallback route is used).
    pub route_type: RequestType,
    pub fallback_route: bool,
    /// All candidates of the route with their weights.
    pub candidates: Vec<Candidate>,
    /// Backends that were skipped before choosing, with the reason.
    pub skipped: Vec<SkippedEntry>,
    /// Attempt order: the chosen backend first, then the other eligible backends in order.
    pub plan: Vec<String>,
    pub chosen: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub enum RouteError {
    UnknownModel(String),
    NoCandidate {
        message: String,
        skipped: Vec<SkippedEntry>,
    },
}

impl RouteError {
    pub fn status(&self) -> StatusCode {
        match self {
            RouteError::UnknownModel(_) => StatusCode::NOT_FOUND,
            RouteError::NoCandidate { .. } => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            RouteError::UnknownModel(message) => message,
            RouteError::NoCandidate { message, .. } => message,
        }
    }

    pub fn skipped(&self) -> &[SkippedEntry] {
        match self {
            RouteError::UnknownModel(_) => &[],
            RouteError::NoCandidate { skipped, .. } => skipped,
        }
    }
}

struct Table {
    candidates: Vec<Candidate>,
    current: Vec<i64>,
    max_cost_per_1k_tokens: f64,
    latency_target_ms: u64,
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

/// Routes requests: cost ceiling, breaker and health state, latency target, then
/// deterministic smooth weighted round robin across the eligible candidates.
pub struct Router {
    aliases: HashMap<String, Vec<String>>,
    tables: Mutex<HashMap<(String, RequestType), Table>>,
    registry: Arc<BackendRegistry>,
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
            let current = vec![0i64; candidates.len()];
            tables.insert(
                (route.alias.clone(), route.request_type),
                Table {
                    candidates,
                    current,
                    max_cost_per_1k_tokens: route.max_cost_per_1k_tokens,
                    latency_target_ms: route.latency_target_ms,
                },
            );
        }

        Router {
            aliases,
            tables: Mutex::new(tables),
            registry: Arc::new(BackendRegistry::from_config(config)),
        }
    }

    pub fn registry(&self) -> &Arc<BackendRegistry> {
        &self.registry
    }

    pub fn choose(
        &self,
        alias: &str,
        request_type: RequestType,
    ) -> Result<RouteOutcome, RouteError> {
        self.choose_at(alias, request_type, Instant::now())
    }

    /// Same as `choose`, with an explicit clock for tests.
    pub fn choose_at(
        &self,
        alias: &str,
        request_type: RequestType,
        now: Instant,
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
            return Err(RouteError::NoCandidate {
                message: format!(
                    "alias `{alias}` has no route for request type `{}`",
                    request_type.as_str()
                ),
                skipped: Vec::new(),
            });
        };

        if table.candidates.is_empty() {
            return Err(RouteError::NoCandidate {
                message: format!(
                    "alias `{alias}`: every backend costs more than the ceiling {:.4} per 1k tokens for request type {}",
                    table.max_cost_per_1k_tokens,
                    key.1.as_str()
                ),
                skipped: Vec::new(),
            });
        }

        let mut skipped_entries: Vec<SkippedEntry> = Vec::new();
        let mut available: Vec<usize> = Vec::new();
        for (i, candidate) in table.candidates.iter().enumerate() {
            let availability = match self.registry.get(&candidate.backend) {
                Some(runtime) => runtime.check_availability(now),
                None => Availability::Skip("backend is not configured".to_string()),
            };
            match availability {
                Availability::Available { .. } => available.push(i),
                Availability::Skip(reason) => {
                    skipped_entries.push(skipped(&candidate.backend, reason));
                }
            }
        }

        if available.is_empty() {
            let detail = skipped_entries
                .iter()
                .map(|s| format!("{}: {}", s.backend, s.reason))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(RouteError::NoCandidate {
                message: format!("alias `{alias}`: no backend available ({detail})"),
                skipped: skipped_entries,
            });
        }

        // Latency target: skip backends over the route target unless every available one is over it.
        let target = table.latency_target_ms;
        let latency_of = |index: usize| -> u64 {
            self.registry
                .get(&table.candidates[index].backend)
                .map(|runtime| runtime.rolling_latency_ms())
                .unwrap_or(0)
        };
        let mut within_target: Vec<usize> = Vec::new();
        let mut over_target: Vec<(usize, u64)> = Vec::new();
        for &index in &available {
            let latency = latency_of(index);
            if latency > target {
                over_target.push((index, latency));
            } else {
                within_target.push(index);
            }
        }

        let (chosen_index, all_over, chosen_latency) = if within_target.is_empty() {
            // Every available candidate is over the target: pick the lowest latency.
            let best = available
                .iter()
                .copied()
                .min_by_key(|&index| (latency_of(index), index))
                .unwrap_or(available[0]);
            (best, true, latency_of(best))
        } else {
            for (index, latency) in &over_target {
                skipped_entries.push(skipped(
                    &table.candidates[*index].backend,
                    format!("rolling latency {latency} ms is over target {target} ms"),
                ));
            }
            // Smooth weighted round robin over the candidates within the target.
            let total_weight: i64 = within_target
                .iter()
                .map(|&index| i64::from(table.candidates[index].weight))
                .sum();
            let mut best = within_target[0];
            let mut best_value = i64::MIN;
            for &index in &within_target {
                table.current[index] += i64::from(table.candidates[index].weight);
                if table.current[index] > best_value {
                    best_value = table.current[index];
                    best = index;
                }
            }
            table.current[best] -= total_weight;
            (best, false, latency_of(best))
        };

        let chosen = table.candidates[chosen_index].backend.clone();
        let mut plan = vec![chosen.clone()];
        if all_over {
            let mut rest: Vec<(u64, usize)> = available
                .iter()
                .copied()
                .filter(|&index| index != chosen_index)
                .map(|index| (latency_of(index), index))
                .collect();
            rest.sort();
            plan.extend(
                rest.iter()
                    .map(|(_, index)| table.candidates[*index].backend.clone()),
            );
        } else {
            for &index in &within_target {
                if index != chosen_index {
                    plan.push(table.candidates[index].backend.clone());
                }
            }
        }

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
        let pick_note = if all_over {
            format!(
                "all candidates are over the latency target {target} ms, picked lowest latency {chosen_latency} ms ({chosen})"
            )
        } else {
            format!("picked {chosen} by weighted round robin (weights: {weights_text})")
        };
        let reason = format!(
            "{route_note}request_type={}, {pick_note}",
            request_type.as_str()
        );

        Ok(RouteOutcome {
            request_type,
            route_type: key.1,
            fallback_route,
            candidates: table.candidates.clone(),
            skipped: skipped_entries,
            plan,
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
