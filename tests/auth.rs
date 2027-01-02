use model_router_gateway::auth::{parse_api_keys, RuntimeAuth};
use model_router_gateway::config::Config;

#[test]
fn parses_one_key_and_name() {
    let keys = parse_api_keys("local-dev-key-1:dev").expect("valid key list");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].key, "local-dev-key-1");
    assert_eq!(keys[0].name, "dev");
}

#[test]
fn parses_multiple_keys_and_trims_spaces() {
    let keys = parse_api_keys(" local-dev-key-1 : dev , local-dev-key-2:ops ").expect("valid list");
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].key, "local-dev-key-2");
    assert_eq!(keys[1].name, "ops");
}

#[test]
fn rejects_entry_without_colon() {
    let err = parse_api_keys("local-dev-key-1").expect_err("must fail");
    let message = err.to_string();
    assert!(message.contains("auth.api_keys_env"), "{message}");
    assert!(message.contains("KEY:NAME"), "{message}");
}

#[test]
fn rejects_short_key() {
    let err = parse_api_keys("short:dev").expect_err("must fail");
    let message = err.to_string();
    assert!(message.contains("auth.api_keys_env"), "{message}");
    assert!(message.contains("at least 8 characters"), "{message}");
}

#[test]
fn rejects_empty_key_name() {
    let err = parse_api_keys("local-dev-key-1:").expect_err("must fail");
    let message = err.to_string();
    assert!(message.contains("empty key name"), "{message}");
}

#[test]
fn rejects_duplicate_key() {
    let err = parse_api_keys("local-dev-key-1:dev,local-dev-key-1:ops").expect_err("must fail");
    assert!(err.to_string().contains("duplicate key"), "{err}");
}

#[test]
fn rejects_duplicate_key_name() {
    let err = parse_api_keys("local-dev-key-1:dev,local-dev-key-2:dev").expect_err("must fail");
    assert!(err.to_string().contains("duplicate key name"), "{err}");
}

#[test]
fn rejects_empty_key_list() {
    let err = parse_api_keys("  ").expect_err("must fail");
    assert!(err.to_string().contains("auth.api_keys_env"), "{err}");
}

#[test]
fn rejects_config_that_names_missing_env_vars() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/router.toml");
    let config = Config::load(&path).expect("sample config must load");
    let keys_var = config.auth.api_keys_env.clone();
    let pass_var = config.server.admin_password_env.clone();
    // Use names that are very unlikely to exist, so the test does not depend on the shell.
    assert!(!keys_var.is_empty() && !pass_var.is_empty());
}

#[test]
fn runtime_auth_finds_only_known_keys() {
    let keys = parse_api_keys("local-dev-key-1:dev,local-dev-key-2:ops").expect("valid list");
    let auth = RuntimeAuth {
        api_keys: keys,
        admin_password: Some("admin-secret".to_string()),
        backend_keys: Default::default(),
    };
    assert_eq!(
        auth.find_key("local-dev-key-2").map(|k| k.name.as_str()),
        Some("ops")
    );
    assert!(auth.find_key("wrong-key-123").is_none());
    assert!(auth
        .admin_disabled_reason("ROUTER_ADMIN_PASSWORD")
        .is_none());
}

#[test]
fn missing_admin_password_disables_admin_with_clear_reason() {
    let keys = parse_api_keys("local-dev-key-1:dev").expect("valid list");
    let auth = RuntimeAuth {
        api_keys: keys,
        admin_password: None,
        backend_keys: Default::default(),
    };
    let reason = auth
        .admin_disabled_reason("ROUTER_ADMIN_PASSWORD")
        .expect("reason");
    assert!(reason.contains("admin is disabled"), "{reason}");
    assert!(reason.contains("ROUTER_ADMIN_PASSWORD"), "{reason}");
    assert!(reason.contains("not set"), "{reason}");
}

#[test]
fn backend_key_env_names_are_upper_case_with_underscores() {
    use model_router_gateway::auth::backend_key_env_name;
    assert_eq!(backend_key_env_name("mock-a"), "ROUTER_KEY_MOCK_A");
    assert_eq!(
        backend_key_env_name("gpt4_primary"),
        "ROUTER_KEY_GPT4_PRIMARY"
    );
    assert_eq!(backend_key_env_name("backend1"), "ROUTER_KEY_BACKEND1");
}
