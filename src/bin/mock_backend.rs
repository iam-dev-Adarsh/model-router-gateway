use std::net::SocketAddr;

use model_router_gateway::mock::{self, MockBackend, MockOptions};

#[tokio::main]
async fn main() {
    if let Err(message) = run().await {
        eprintln!("mock-backend error: {message}");
        std::process::exit(2);
    }
}

async fn run() -> Result<(), String> {
    let mut options = MockOptions::default();
    let mut port: u16 = 9001;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--name" => options.name = value()?,
            "--port" => {
                port = value()?
                    .parse()
                    .map_err(|_| "--port must be a number between 1 and 65535".to_string())?
            }
            "--latency-ms" => {
                options.latency_ms = value()?
                    .parse()
                    .map_err(|_| "--latency-ms must be a whole number".to_string())?
            }
            "--error-rate" => {
                options.error_rate = value()?
                    .parse()
                    .map_err(|_| "--error-rate must be a number between 0.0 and 1.0".to_string())?
            }
            "--chunk-ms" => {
                options.chunk_ms = value()?
                    .parse()
                    .map_err(|_| "--chunk-ms must be a whole number".to_string())?
            }
            "--words" => {
                options.words_per_reply = value()?
                    .parse()
                    .map_err(|_| "--words must be a whole number between 1 and 64".to_string())?
            }
            "--recover-after-ms" => {
                options.recover_after_ms = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--recover-after-ms must be a whole number".to_string())?,
                )
            }
            "--fail-after-chunks" => {
                options.fail_after_chunks = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--fail-after-chunks must be a whole number".to_string())?,
                )
            }
            "--hang" => options.hang = true,
            "--help" | "-h" => {
                println!(
                    "usage: mock-backend [--name NAME] [--port PORT] [--latency-ms N] [--error-rate 0..1] [--hang] [--recover-after-ms N] [--chunk-ms N] [--words N] [--fail-after-chunks N]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if !(0.0..=1.0).contains(&options.error_rate) {
        return Err(format!(
            "--error-rate must be between 0.0 and 1.0, got {}",
            options.error_rate
        ));
    }
    if !(1..=64).contains(&options.words_per_reply) {
        return Err(format!(
            "--words must be between 1 and 64, got {}",
            options.words_per_reply
        ));
    }
    if port == 0 {
        return Err("--port must be between 1 and 65535".to_string());
    }

    let name = options.name.clone();
    let backend = MockBackend::new(options);
    let addr: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .map_err(|_| format!("bad address 127.0.0.1:{port}"))?;
    eprintln!("mock-backend {name} listening on http://{addr}");
    mock::run(backend, addr)
        .await
        .map_err(|e| format!("server error: {e}"))
}
