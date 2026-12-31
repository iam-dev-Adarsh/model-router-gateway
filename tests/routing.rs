mod common;

use std::collections::HashMap;

use common::{base_config, with_route};
use model_router_gateway::config::{Config, RequestType};
use model_router_gateway::router::{classify_request, estimate_prompt_tokens, RouteError, Router};
use serde_json::json;

fn router_from(text: &str) -> Router {
    Router::new(&Config::parse(text).expect("config must be valid"))
}

fn short_body() -> serde_json::Value {
    json!({"model": "chat-default", "messages": [{"role": "user", "content": "hi"}]})
}

fn choose_n(router: &Router, alias: &str, request_type: RequestType, n: usize) -> Vec<String> {
    (0..n)
        .map(|_| {
            router
                .choose(alias, request_type)
                .expect("route must exist")
                .chosen
        })
        .collect()
}

fn count(chosen: &[String], name: &str) -> usize {
    chosen.iter().filter(|c| c.as_str() == name).count()
}

#[test]
fn weighted_round_robin_follows_route_weights() {
    // Route weights are mock-a=3, mock-b=2.
    let router = router_from(&base_config());
    let picks = choose_n(&router, "chat-default", RequestType::Chat, 10);
    assert_eq!(count(&picks, "mock-a"), 6, "picks: {picks:?}");
    assert_eq!(count(&picks, "mock-b"), 4, "picks: {picks:?}");
    assert_eq!(
        picks,
        vec![
            "mock-a", "mock-b", "mock-a", "mock-b", "mock-a", "mock-a", "mock-b", "mock-a",
            "mock-b", "mock-a"
        ]
    );
}

#[test]
fn route_weights_override_backend_weight() {
    // Backend weights are 3 and 2, route weights flip them to 1 and 3.
    let text = base_config().replace(
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
        "weights = { \"mock-a\" = 1, \"mock-b\" = 3 }",
    );
    let router = router_from(&text);
    let picks = choose_n(&router, "chat-default", RequestType::Chat, 4);
    assert_eq!(count(&picks, "mock-b"), 3, "picks: {picks:?}");
    assert_eq!(count(&picks, "mock-a"), 1, "picks: {picks:?}");
}

#[test]
fn backend_weight_is_used_when_route_has_no_weights() {
    let text = base_config().replace(
        "weights = { \"mock-a\" = 3, \"mock-b\" = 2 }",
        "weights = {}",
    );
    let router = router_from(&text);
    let picks = choose_n(&router, "chat-default", RequestType::Chat, 5);
    assert_eq!(count(&picks, "mock-a"), 3, "picks: {picks:?}");
    assert_eq!(count(&picks, "mock-b"), 2, "picks: {picks:?}");
}

#[test]
fn cost_ceiling_excludes_expensive_backends() {
    // mock-b costs 0.50 per 1k tokens. A ceiling of 0.30 keeps only mock-a.
    let text = base_config().replace(
        "max_cost_per_1k_tokens = 1.00",
        "max_cost_per_1k_tokens = 0.30",
    );
    let router = router_from(&text);
    let outcome = router
        .choose("chat-default", RequestType::Chat)
        .expect("route must exist");
    let names: Vec<&str> = outcome
        .candidates
        .iter()
        .map(|c| c.backend.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["mock-a"],
        "mock-b is above the ceiling and must be removed"
    );
    let picks = choose_n(&router, "chat-default", RequestType::Chat, 5);
    assert!(picks.iter().all(|p| p == "mock-a"), "picks: {picks:?}");
}

#[test]
fn cost_ceiling_rejects_when_all_backends_are_too_expensive() {
    let text = base_config().replace(
        "max_cost_per_1k_tokens = 1.00",
        "max_cost_per_1k_tokens = 0.05",
    );
    let router = router_from(&text);
    let err = router
        .choose("chat-default", RequestType::Chat)
        .expect_err("no backend fits the ceiling");
    assert!(matches!(err, RouteError::NoCandidate { .. }));
    assert_eq!(err.status().as_u16(), 503);
    assert!(err.message().contains("ceiling"), "{}", err.message());
    assert!(err.message().contains("chat-default"), "{}", err.message());
}

#[test]
fn candidates_carry_weights_in_alias_order() {
    let router = router_from(&base_config());
    let outcome = router
        .choose("chat-default", RequestType::Chat)
        .expect("route must exist");
    let pairs: Vec<(&str, u32)> = outcome
        .candidates
        .iter()
        .map(|c| (c.backend.as_str(), c.weight))
        .collect();
    assert_eq!(pairs, vec![("mock-a", 3), ("mock-b", 2)]);
    assert!(outcome.reason.contains("route=chat"), "{}", outcome.reason);
    assert!(
        outcome.reason.contains("weighted round robin"),
        "{}",
        outcome.reason
    );
}

#[test]
fn tools_request_is_classified_as_tool_use_and_uses_tool_use_route() {
    let text = with_route("tool_use", "chat-default", "\"mock-b\" = 1");
    let router = router_from(&text);
    let body = json!({
        "model": "chat-default",
        "messages": [{"role": "user", "content": "look up order 42"}],
        "tools": [{"type": "function", "function": {"name": "lookup_order"}}]
    });
    assert_eq!(classify_request(&body, 4000), RequestType::ToolUse);
    let outcome = router
        .choose("chat-default", RequestType::ToolUse)
        .expect("tool route must exist");
    assert_eq!(outcome.chosen, "mock-b");
    assert_eq!(outcome.route_type, RequestType::ToolUse);
    assert!(!outcome.fallback_route);
    assert!(
        outcome.reason.contains("route=tool_use"),
        "{}",
        outcome.reason
    );
}

#[test]
fn long_prompt_is_classified_as_long_context_and_uses_long_context_route() {
    let text = with_route("long_context", "chat-default", "\"mock-b\" = 1")
        .replace("long_context_tokens = 4000", "long_context_tokens = 100");
    let router = router_from(&text);
    let body = json!({
        "model": "chat-default",
        "messages": [{"role": "user", "content": "a".repeat(400)}]
    });
    assert_eq!(classify_request(&body, 100), RequestType::LongContext);
    let outcome = router
        .choose("chat-default", RequestType::LongContext)
        .expect("long context route must exist");
    assert_eq!(outcome.chosen, "mock-b");
    assert!(
        outcome.reason.contains("route=long_context"),
        "{}",
        outcome.reason
    );
}

#[test]
fn classification_threshold_switches_between_chat_and_long_context() {
    let body = json!({
        "model": "chat-default",
        "messages": [{"role": "user", "content": "x".repeat(60)}]
    });
    let tokens = estimate_prompt_tokens(&body);
    assert_eq!(tokens, 16, "4 framing chars + 60 chars = 16 tokens");
    assert_eq!(classify_request(&body, 15), RequestType::LongContext);
    assert_eq!(classify_request(&body, 16), RequestType::Chat);
    assert_eq!(classify_request(&short_body(), 4000), RequestType::Chat);
}

#[test]
fn tools_win_over_long_context() {
    let body = json!({
        "model": "chat-default",
        "messages": [{"role": "user", "content": "x".repeat(4000)}],
        "tools": [{"type": "function", "function": {"name": "f"}}]
    });
    assert_eq!(classify_request(&body, 10), RequestType::ToolUse);
}

#[test]
fn missing_request_type_route_falls_back_to_chat_route() {
    let router = router_from(&base_config());
    let outcome = router
        .choose("chat-default", RequestType::ToolUse)
        .expect("chat route is the fallback");
    assert!(outcome.fallback_route);
    assert_eq!(outcome.route_type, RequestType::Chat);
    assert_eq!(outcome.chosen, "mock-a");
    assert!(outcome.reason.contains("fallback"), "{}", outcome.reason);
}

#[test]
fn unknown_alias_is_rejected_with_404() {
    let router = router_from(&base_config());
    let err = router
        .choose("ghost", RequestType::Chat)
        .expect_err("unknown alias must fail");
    assert!(matches!(err, RouteError::UnknownModel(_)));
    assert_eq!(err.status().as_u16(), 404);
    assert!(err.message().contains("ghost"), "{}", err.message());
}

#[test]
fn empty_tools_list_is_not_tool_use() {
    let body = json!({
        "model": "chat-default",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": []
    });
    assert_eq!(classify_request(&body, 4000), RequestType::Chat);
}

#[test]
fn prompt_token_estimate_counts_message_parts_and_tools() {
    let parts_body = json!({
        "messages": [{"role": "user", "content": [{"type": "text", "text": "12345678"}]}]
    });
    // 4 framing chars + 8 text chars = 12 chars = 3 tokens.
    assert_eq!(estimate_prompt_tokens(&parts_body), 3);

    let with_tools = json!({
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"type": "function", "function": {"name": "lookup_order"}}]
    });
    assert!(estimate_prompt_tokens(&with_tools) > estimate_prompt_tokens(&short_body()));
    let _: HashMap<String, u32> = HashMap::new();
}
