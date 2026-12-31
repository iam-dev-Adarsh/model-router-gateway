# Model Router Gateway

One HTTP gateway in front of several model backends. It accepts chat-completions requests, picks a backend by route rules, streams the reply back, counts tokens and cost, and writes one JSON log line per request. This is Day 1 of a 5-day build: routing, config validation, streaming proxy, a mock backend and a small admin page are in place. Health checks, circuit breakers, retries, queueing, API key limits and charts come next.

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
export ROUTER_API_KEYS="local-dev-key-1:dev"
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

Open `http://127.0.0.1:8080/admin` and log in with user `admin` and the value of `ROUTER_ADMIN_PASSWORD`.

## Change backend behavior on demand

Each mock backend has a control endpoint. No restart needed:

```bash
curl -s -X POST http://127.0.0.1:9001/control -H "Content-Type: application/json" -d '{"hang":true}'
curl -s -X POST http://127.0.0.1:9001/control -H "Content-Type: application/json" -d '{"latency_ms":500,"error_rate":0.5}'
curl -s -X POST http://127.0.0.1:9001/control/recover
```

Mock flags: `--name`, `--port`, `--latency-ms`, `--error-rate 0..1`, `--hang`, `--recover-after-ms`, `--chunk-ms`, `--words`.

## Config, routes and logs

- `config/router.toml` is the sample config: three mock backends and one alias, `chat-default`, with chat, long context and tool use routes.
- `docs/design.md` has the routing decision record, the full config schema field by field, and the design reasons.
- The gateway writes one JSON log line per chat request to stdout with `request_id`, `alias`, `backend`, `reason`, `status`, `ms`, `tokens` and `cost_usd`.

## Tests

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```
