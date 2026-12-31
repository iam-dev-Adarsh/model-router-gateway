# Model Router Gateway

One HTTP gateway in front of several model backends. It accepts chat-completions requests, picks a backend by route rule, health, latency and cost, retries and falls back when a backend fails, streams the reply back, counts tokens and cost, and writes one JSON log line per request. This is Day 2 of a 5-day build. Routing policies, active and passive health checks, circuit breakers, retries, fallbacks, a priority queue and a live admin page are in place. Per-key rate limits and quotas, Prometheus metrics, charts and Docker come next.

## What you need

- Rust 1.80 or newer (stable) and `cargo`
- `bash` and `curl` for the sample load script

## Build

```bash
cargo build --release
```

This builds two binaries: `target/release/gateway` and `target/release/mock-backend`.

## Run locally

Secrets come from the environment, never from the config file. Set two values once in this shell:

```bash
export ROUTER_API_KEYS="local-dev-key-1:dev,local-dev-key-2:batch"
export ROUTER_ADMIN_PASSWORD="change-me-admin"
```

Start the three mock backends (from `config/router.toml`: 9001, 9002, 9003). Use one terminal each, or add `&` to each line:

```bash
./target/release/mock-backend --name mock-a --port 9001 --latency-ms 50
./target/release/mock-backend --name mock-b --port 9002 --latency-ms 100 --chunk-ms 10
./target/release/mock-backend --name mock-c --port 9003 --latency-ms 10
```

Start the gateway in a fourth terminal (same `export` lines as above):

```bash
./target/release/gateway --config config/router.toml
```

## Try it

```bash
# sample requests: health, models, chat, stream, tool use, errors
scripts/load.sh

# or one request by hand
curl -s http://127.0.0.1:8080/v1/chat/completions \
  -H "Authorization: Bearer local-dev-key-1" \
  -H "Content-Type: application/json" \
  -d '{"model":"chat-default","stream":true,"messages":[{"role":"user","content":"Hello"}]}'
```

Open `http://127.0.0.1:8080/admin` and log in with user `admin` and the value of `ROUTER_ADMIN_PASSWORD`. The page shows each backend state (closed, open, half-open), failures, last health check, rolling latency and breaker open count, plus the queue and recent requests.

## When a backend fails

- A health check runs on every backend at start and then every `health_interval_ms`. If a check fails, or if a backend fails `max_failures` requests in a row, its breaker opens and the backend gets no traffic for `open_ms`. Traffic moves to the other healthy backends.
- After `open_ms` the breaker goes half-open and lets one probe through: one request or one health check. If the probe works, the breaker closes and counters reset. If it fails, the breaker opens again and the wait doubles, up to 8 times `open_ms`.
- A failed request is retried on the next candidate in the plan, with a short random backoff, but only before any byte of the reply reaches the client. If every candidate fails, the client gets a 502 that names each backend and why it failed.
- Once a stream has started, the gateway never retries. If the stream breaks, the client gets a final SSE error event with the backend name and reason, and the request is logged as a partial failure.
- A backend over the route `latency_target_ms` is skipped when another candidate fits. If every candidate is over it, the gateway picks the one with the lowest rolling latency and says so in the routing reason.
- At most `max_concurrent` requests run at once. Extra requests wait in a queue ordered by key priority. If the queue is full or the wait times out, the client gets a 503 with a JSON message and a `Retry-After` header.

## Change backend behavior on demand

Each mock backend has a control endpoint. No restart needed:

```bash
curl -s -X POST http://127.0.0.1:9001/control -H "Content-Type: application/json" -d '{"hang":true}'
curl -s -X POST http://127.0.0.1:9001/control -H "Content-Type: application/json" -d '{"latency_ms":500,"error_rate":0.5}'
curl -s -X POST http://127.0.0.1:9001/control -H "Content-Type: application/json" -d '{"fail_after_chunks":2}'
curl -s -X POST http://127.0.0.1:9001/control/recover
```

Mock flags: `--name`, `--port`, `--latency-ms`, `--error-rate 0..1`, `--hang`, `--recover-after-ms`, `--chunk-ms`, `--words`, `--fail-after-chunks`.

## Config, routes and logs

- `config/router.toml` is the sample config: three mock backends and one alias, `chat-default`, with chat, long context and tool use routes.
- `docs/design.md` has the routing decision record, the full config schema field by field, the breaker state machine, the retry safety rule, the queue policy and the latency target rule.
- The gateway writes one JSON log line per chat request to stdout with `request_id`, `alias`, `backend`, `reason`, `status`, `ms`, `wait_ms`, `tokens`, `cost_usd`, `retries`, `attempts` and `skipped`.

## Tests

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```
