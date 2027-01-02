use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use model_router_gateway::auth;
use model_router_gateway::config::{Config, RateLimitsConfig};
use model_router_gateway::limits::KeyLimits;
use model_router_gateway::server::{self, AppState};

#[tokio::main]
async fn main() {
    if let Err(message) = run().await {
        eprintln!("{message}");
        std::process::exit(2);
    }
}

async fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `gateway config check [--config PATH]` validates a config file and exits.
    if args.len() >= 2 && args[0] == "config" && args[1] == "check" {
        let mut config_path =
            std::env::var("ROUTER_CONFIG").unwrap_or_else(|_| "config/router.toml".to_string());
        let mut rest = args.iter().skip(2);
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "--config" => {
                    config_path = rest.next().ok_or("--config needs a path")?.clone();
                }
                "--help" | "-h" => {
                    println!("usage: gateway config check [--config config/router.toml]");
                    return Ok(());
                }
                other => return Err(format!("unknown argument `{other}`")),
            }
        }
        return config_check(Path::new(&config_path));
    }

    let mut config_path =
        std::env::var("ROUTER_CONFIG").unwrap_or_else(|_| "config/router.toml".to_string());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--config" => {
                config_path = rest.next().ok_or("--config needs a path")?.clone();
            }
            "--help" | "-h" => {
                println!(
                    "usage: gateway [--config config/router.toml]\n       gateway config check [--config config/router.toml]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    let config = Config::load(Path::new(&config_path)).map_err(|e| e.to_string())?;
    let runtime_auth = auth::resolve_env(&config).map_err(|e| e.to_string())?;
    if let Some(reason) = runtime_auth.admin_disabled_reason(&config.server.admin_password_env) {
        eprintln!("{reason}");
    }
    let host = config.server.host.clone();
    let port = config.server.port;
    let state = AppState::new_with_config_path(config, runtime_auth, PathBuf::from(&config_path))?;
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|_| format!("server.host: `{host}` is not a valid listen address"))?;

    // SIGHUP reloads the config file. A bad file is logged and ignored.
    #[cfg(unix)]
    {
        let reload_state = state.clone();
        tokio::spawn(async move {
            let mut signal =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
                    Ok(signal) => signal,
                    Err(err) => {
                        eprintln!("cannot listen for SIGHUP: {err}");
                        return;
                    }
                };
            while signal.recv().await.is_some() {
                let _ = reload_state.reload();
            }
        });
    }

    eprintln!("gateway listening on http://{addr}");
    server::run(state, addr)
        .await
        .map_err(|e| format!("server error: {e}"))
}

/// Load and validate a config file, then print every backend, route and limit.
fn config_check(path: &Path) -> Result<(), String> {
    let config = Config::load(path).map_err(|e| e.to_string())?;
    println!("config OK: {}", path.display());
    println!("backends ({}):", config.backends.len());
    for backend in &config.backends {
        println!(
            "  {}  url={}  weight={}  cost_per_1k_tokens={:.2}  max_failures={}  open_ms={}",
            backend.name,
            backend.url,
            backend.weight,
            backend.cost_per_1k_tokens,
            backend.max_failures,
            backend.open_ms
        );
    }
    println!("routes ({}):", config.routes.len());
    for route in &config.routes {
        let weights = if route.weights.is_empty() {
            "backend weights".to_string()
        } else {
            let mut pairs: Vec<(&String, &u32)> = route.weights.iter().collect();
            // Sort by name so the output is the same on every run.
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            pairs
                .iter()
                .map(|(name, weight)| format!("{name}={weight}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "  {}  request_type={}  max_cost_per_1k_tokens={:.2}  latency_target_ms={}  weights={}",
            route.alias,
            route.request_type.as_str(),
            route.max_cost_per_1k_tokens,
            route.latency_target_ms,
            weights
        );
    }
    print_limits("rate limits:", &config.rate_limits);
    Ok(())
}

fn print_limits(title: &str, rate_limits: &RateLimitsConfig) {
    let default_limits = KeyLimits::for_key(rate_limits, "");
    println!(
        "{title}\n  default  requests_per_minute={}  tokens_per_minute={}  daily_token_quota={}",
        default_limits.requests_per_minute,
        default_limits.tokens_per_minute,
        default_limits.daily_token_quota
    );
    for key in rate_limits.keys.keys() {
        let limits = KeyLimits::for_key(rate_limits, key);
        println!(
            "  {key}  requests_per_minute={}  tokens_per_minute={}  daily_token_quota={}",
            limits.requests_per_minute, limits.tokens_per_minute, limits.daily_token_quota
        );
    }
}
