use std::process::Command;

fn gateway() -> Command {
    Command::new(env!("CARGO_BIN_EXE_gateway"))
}

#[test]
fn config_check_accepts_sample_config_and_prints_parts() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/router.toml");
    let output = gateway()
        .args(["config", "check", "--config"])
        .arg(&path)
        .output()
        .expect("run gateway");
    assert!(
        output.status.success(),
        "expected exit 0, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("config OK:"), "{stdout}");
    assert!(stdout.contains("backends (3):"), "{stdout}");
    assert!(
        stdout.contains("mock-a  url=http://127.0.0.1:9001"),
        "{stdout}"
    );
    assert!(
        stdout.contains("mock-c  url=http://127.0.0.1:9003"),
        "{stdout}"
    );
    assert!(stdout.contains("routes (3):"), "{stdout}");
    assert!(
        stdout.contains("chat-default  request_type=chat  max_cost_per_1k_tokens=1.00  latency_target_ms=2000  weights=mock-a=3, mock-b=2"),
        "{stdout}"
    );
    assert!(stdout.contains("request_type=long_context"), "{stdout}");
    assert!(stdout.contains("request_type=tool_use"), "{stdout}");
    assert!(stdout.contains("rate limits:"), "{stdout}");
    assert!(
        stdout.contains(
            "default  requests_per_minute=60  tokens_per_minute=60000  daily_token_quota=500000"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "batch  requests_per_minute=10  tokens_per_minute=5000  daily_token_quota=20000"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "dev  requests_per_minute=120  tokens_per_minute=120000  daily_token_quota=1000000"
        ),
        "{stdout}"
    );
}

#[test]
fn config_check_rejects_broken_field_with_clear_error() {
    let base = include_str!("../config/router.toml");
    let broken = base.replace("port = 8080", "port = 0");
    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "router-config-check-{}-{run_id}.toml",
        std::process::id()
    ));
    std::fs::write(&path, &broken).expect("write temp config");
    let output = gateway()
        .args(["config", "check", "--config"])
        .arg(&path)
        .output()
        .expect("run gateway");
    let _ = std::fs::remove_file(&path);
    assert!(!output.status.success(), "broken config must exit non zero");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("config error:"), "{stderr}");
    assert!(stderr.contains("server.port"), "{stderr}");
    assert!(stderr.contains("1 and 65535"), "{stderr}");
    assert!(
        String::from_utf8_lossy(&output.stdout).is_empty(),
        "no config summary on error"
    );
}

#[test]
fn config_check_rejects_unknown_backend_in_alias() {
    let base = include_str!("../config/router.toml");
    let broken = base.replace(
        "backends = [\"mock-a\", \"mock-b\", \"mock-c\"]",
        "backends = [\"mock-a\", \"ghost\"]",
    );
    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "router-config-check-{}-{run_id}.toml",
        std::process::id()
    ));
    std::fs::write(&path, &broken).expect("write temp config");
    let output = gateway()
        .args(["config", "check", "--config"])
        .arg(&path)
        .output()
        .expect("run gateway");
    let _ = std::fs::remove_file(&path);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("aliases[0].backends[1]"), "{stderr}");
    assert!(stderr.contains("ghost"), "{stderr}");
}
