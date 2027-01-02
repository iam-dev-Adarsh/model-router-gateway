use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::BackendConfig;
use crate::resilience::BackendRegistry;

/// Run active health checks for one backend: one check at start, then one
/// every `health_interval_ms`. The task stops when `active_generation` moves on
/// after a config reload, so old backends get no more checks.
pub async fn run(
    backend: BackendConfig,
    client: reqwest::Client,
    registry: Arc<BackendRegistry>,
    generation: u64,
    active_generation: Arc<AtomicU64>,
) {
    let url = format!(
        "{}{}",
        backend.url.trim_end_matches('/'),
        backend.health_path
    );
    let interval = Duration::from_millis(backend.health_interval_ms);
    let timeout = Duration::from_millis(backend.health_timeout_ms);
    loop {
        if active_generation.load(Ordering::SeqCst) != generation {
            return;
        }
        let started = Instant::now();
        let result = client.get(&url).timeout(timeout).send().await;
        let latency_ms = started.elapsed().as_millis() as u64;
        let ok = match result {
            Ok(response) => response.status().is_success(),
            Err(_) => false,
        };
        if active_generation.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(runtime) = registry.get(&backend.name) {
            runtime.record_health_result(Instant::now(), ok, latency_ms);
        }
        tokio::time::sleep(interval).await;
    }
}
