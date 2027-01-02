# Model Router Gateway

One HTTP gateway in front of several model backends. It accepts chat-completions requests, picks a backend by route rule, health, latency and cost, retries and falls back when a backend fails, streams the reply back, counts tokens and cost, enforces per-key rate limits and daily quotas, and writes one JSON log line per request. This is Day 3 of a 5-day build. Day 3 adds per-key limits, cost tracking, Prometheus metrics on `/metrics`, an upgraded admin dashboard, chaos scripts and Docker packaging.

## What you need

- Rust 1.80 or newer (stable) and `cargo`
- `bash` and `curl` for the scripts
- Docker with the Compose plugin for the container option (optional)

## Live demo

Public HTTPS link (Modal, free monthly credit, scales to zero when idle):

```
https://iam-dev-adarsh--model-router-gateway-gateway.us-east.modal.run
```

```bash
curl -sS https://iam-dev-adarsh--model-router-gateway-gateway.us-east.modal.run/healthz
curl -sS https://iam-dev-adarsh--model-router-gateway-gateway.us-east.modal.run/v1/models \
  -H "Authorization: Bearer mrg-dev-live-7f3c9a21d4b8"
curl -sS https://iam-dev-adarsh--model-router-gateway-gateway.us-east.modal.run/v1/chat/completions \
  -H "Authorization: Bearer mrg-dev-live-7f3c9a21d4b8" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"say hello"}]}'
```

See `docs/live-demo.md` for all endpoints, real output, the plan and deploy
notes. Admin password is in the Modal secret `router-admin`, not in the repo.

## Docs and ops files

- `docs/openapi.yaml`: OpenAPI spec for the public API, admin API and mock control endpoints.
- `docs/api-examples.md`: copy paste curl commands with real example output from a live run.
- `ops/alerts.yml`: Prometheus alert rules for backends down, open breakers, 429 share, error rate, p99 latency and queue wait.
- `ops/grafana-dashboard.json`: Grafana dashboard to import (requests per second, error rate, latency percentiles, breaker state, queue depth, tokens and cost per key).
- `scripts/install.sh`: install script for a clean Ubuntu 22.04 or 24.04 machine with only curl.
- `ops/decisions.md`: short notes on queue bounds, fixed limit windows, breakers vs retries, config snapshots, in-memory counters and plain HTTP behind a proxy.
- `CHANGELOG.md`: 1.0.0 feature list.
- `docs/design.md`: full design, schema, metrics and log fields.

## Environment variables

No secret is stored in a committed file. Set these before you start the gateway or compose:

| Variable | Required | Meaning |
| --- | --- | --- |
| `ROUTER_API_KEYS` | Yes | Client API keys as `KEY:NAME` pairs, for example `local-dev-key-1:dev,local-dev-key-2:batch`. Each key is at least 8 characters. |
| `ROUTER_ADMIN_PASSWORD` | No | Admin page password, at least 8 characters. If it is missing or short, the API still works but `/admin` and `/admin/api/*` answer 503 and say why. |
| `ROUTER_KEY_<BACKEND_NAME>` | No | Backend API key, upper case with `-` changed to `_` (for example `ROUTER_KEY_MOCK_A`). Sent to that backend as `Authorization: Bearer <value>`. |

The variable names for client keys and the admin password come from `config/router.toml` (`auth.api_keys_env`, `server.admin_password_env`). Backend key names (`ROUTER_KEY_<BACKEND_NAME>`) are read for every backend in `[[backends]]`.

## Install and run with Docker (one command)

```bash
cp .env.example .env
# edit .env and set real values for ROUTER_API_KEYS and ROUTER_ADMIN_PASSWORD
docker compose up --build
```

Compose reads `ROUTER_API_KEYS`, `ROUTER_ADMIN_PASSWORD` and `ROUTER_KEY_*` from your shell or from `.env` in the repo root. `.env` is gitignored. This builds one image with the `gateway` and `mock-backend` binaries and starts four services: `gateway` on port 8080 and `mock-a`, `mock-b`, `mock-c` on ports 9001, 9002, 9003 inside the compose network. The gateway uses `config/router.docker.toml`. All services have healthchecks. The gateway starts after the three mocks are healthy.

- Gateway: `http://127.0.0.1:8080`
- Admin page: `http://127.0.0.1:8080/admin` (user `admin`, password from `ROUTER_ADMIN_PASSWORD`)
- Metrics: `http://127.0.0.1:8080/metrics`

Stop it with `docker compose down`.

## Build and run locally

```bash
cargo build --release
```

This builds two binaries: `target/release/gateway` and `target/release/mock-backend`.

Secrets come from the environment, never from the config file:

```bash
export ROUTER_API_KEYS="local-dev-key-1:dev,local-dev-key-2:batch"
export ROUTER_ADMIN_PASSWORD="change-me-admin"
# optional backend keys
# export ROUTER_KEY_MOCK_A="backend-a-secret"
```

Start the three mock backends (ports from `config/router.toml`: 9001, 9002, 9003). Use one terminal each, or add `&` to each line:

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
  -d '{"model":"chat-default","messages":[{"role":"user","content":"Hello"}]}'
```

Open `http://127.0.0.1:8080/admin` and log in with user `admin` and the value of `ROUTER_ADMIN_PASSWORD`. Login sets a signed HttpOnly `router_admin` cookie that lasts 8 hours; Log out clears it. After 5 login tries in a minute from one IP the next try gets 429 with `Retry-After`. The page shows queue depth bars, per backend state, latency, requests per minute, error rate and traffic split bars, cost and tokens per key, per backend and per UTC day, key limits with reset times, the last 20 requests with a one line routing reason, and the routes.

## Per-key limits and cost

`[rate_limits]` in the config sets defaults for every key, and `[rate_limits.keys.<name>]` overrides them per key name. Sample values:

| Key | Requests / min | Tokens / min | Daily token quota |
| --- | --- | --- | --- |
| default | 60 | 60000 | 500000 |
| `dev` | 120 | 120000 | 1000000 |
| `batch` | 10 | 5000 | 20000 |

- Windows are fixed and aligned: the minute window starts at the minute start, the day window starts at 00:00 UTC.
- Check order: requests per minute, then tokens per minute, then the daily quota. Limits are checked before any backend is picked.
- Over the limit returns HTTP 429 with a `Retry-After` header (whole seconds) and a JSON body that names the key, the limit, the value, the used amount and the reset time:

```json
{"error":{"message":"key `batch` is over its requests_per_minute limit (10 requests per minute, used 10); resets at 1798868160000 ms (in 53 s)","type":"rate_limit_error","code":"rate_limited","key":"batch","limit":"requests_per_minute","limit_value":10,"used":10,"window":"minute","reset_at_ms":1798868160000,"retry_after":53}}
```

- Tokens are debited when a request finishes with status 200, so a rejected request uses no request slot and no tokens.
- Cost per request is `total_tokens / 1000 * backend.cost_per_1k_tokens`, rounded to 8 decimals. Running totals since start, per key, per backend and per UTC day are in `/admin/api/status` under `usage`.

Rules and examples are in `docs/design.md` sections 18 and 19.

## Scrape metrics

```bash
curl -s http://127.0.0.1:8080/metrics
```

`GET /metrics` needs no auth and returns Prometheus text format. Metrics:

- `router_requests_total{route,backend,status}` (counter)
- `router_request_duration_seconds{route}` (histogram)
- `router_tokens_total{key,backend,kind}` (counter, kind is `prompt` or `completion`)
- `router_cost_usd_total{key,backend}` (counter)
- `router_breaker_state{backend}` (gauge: 0 closed, 1 half-open, 2 open)
- `router_breaker_opens_total{backend}` (counter)
- `router_health_check_failures_total{backend}` (counter)
- `router_queue_depth{state}` (gauge: `active` or `waiting`)
- `router_queue_wait_seconds` (histogram)
- `router_retries_total{route,backend}` (counter)
- `router_rate_limited_total{key,limit}` (counter)

Prometheus scrape config example:

```yaml
scrape_configs:
  - job_name: model-router-gateway
    static_configs:
      - targets: ["127.0.0.1:8080"]
```

## Reload the config without a restart

Edit `config/router.toml` and send SIGHUP to the gateway process:

```bash
kill -HUP "$(pgrep -x gateway)"
```

The gateway validates the new file first. A valid file applies to the next request (routes, backends, backend keys, rate limit keys); requests already in flight keep the config they started with. A broken file is rejected with one `config_reload` log line that gives the reason, and the old config keeps serving.

## Run the load run

```bash
scripts/load_run.sh
```

This starts three mocks and the gateway, sets mock-a to `error_rate 1.0`, sends 300 chat requests at concurrency 16, prints the numbers and writes `docs/load-run.md`. Stop any stack on ports 9001 to 9003 and 8080 first.

## Run the chaos scripts

Each script starts its own three mock backends and gateway from the sample config on ports 9001, 9002, 9003 and 8080, runs its scenario, cleans up and prints a `PASS:` or `FAIL:` line at the end. Stop any local stack on those ports first. Use `KEEP=1` to keep the processes and read the temp logs.

```bash
scripts/chaos_backend_failure.sh
scripts/chaos_breaker_cycle.sh
scripts/chaos_queue_fill.sh
scripts/chaos_rate_limit.sh
```

They need `target/release/gateway` and `target/release/mock-backend` from `cargo build --release` (or the debug binaries from `cargo build`).

## When a backend fails

- Active health checks run at start and every `health_interval_ms`. A failed check, or `max_failures` failed requests in a row, opens the breaker and skips the backend for `open_ms`. Traffic moves to the other healthy backends.
- After `open_ms` the breaker goes half-open and lets one probe through. A working probe closes it. A failed probe opens it again and doubles the wait, up to 8 times `open_ms`.
- A failed request is retried on the next candidate with a short random backoff, only before any byte of the reply reaches the client. If every candidate fails, the client gets a 502 that names each backend and why it failed.
- Once a stream starts, the gateway never retries. A broken stream ends with an SSE error event and is logged as a partial failure.
- At most `max_concurrent` requests run at once. Extra requests wait in a priority queue. Queue full or wait timeout returns 503 with `Retry-After`.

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

- `config/router.toml` is the sample config for local runs: three mock backends, alias `chat-default`, three routes and per-key rate limits.
- `config/router.docker.toml` is the same for Docker Compose: host `0.0.0.0` and mock URLs by service name.
- `docs/design.md` has the routing decision record, config schema, breaker state machine, retry safety rule, queue policy, limit rules, cost model and metrics list.
- The gateway writes one JSON log line per chat request to stdout with `ts_ms`, `request_id`, `key`, `route`, `backend`, `reason`, `status`, `latency_ms`, `wait_ms`, `retries`, `partial`, `rate_limited`, `tokens`, `cost_usd`, `attempts`, `skipped` and `fallbacks_tried`. It also writes one line per config reload and per breaker change. The request id comes from the `X-Request-Id` request header when present, else the gateway makes one, and it is echoed in the `X-Request-Id` response header.

## Tests

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```
