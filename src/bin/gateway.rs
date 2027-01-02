use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use model_router_gateway::auth;
use model_router_gateway::config::Config;
use model_router_gateway::server::{self, AppState};

#[tokio::main]
async fn main() {
    if let Err(message) = run().await {
        eprintln!("{message}");
        std::process::exit(2);
    }
}

async fn run() -> Result<(), String> {
    let mut config_path =
        std::env::var("ROUTER_CONFIG").unwrap_or_else(|_| "config/router.toml".to_string());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                config_path = args.next().ok_or("--config needs a path")?;
            }
            "--help" | "-h" => {
                println!("usage: gateway [--config config/router.toml]");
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
