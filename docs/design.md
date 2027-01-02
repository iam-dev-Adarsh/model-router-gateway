# Design: Model Router Gateway, Days 1 to 4

## 1. What this service is

The gateway sits between clients that speak the OpenAI chat-completions API and a set of model backends. It owns routing, health tracking, fallbacks, circuit breakers, retries, queueing, per-key limits, cost accounting and the admin view. The backend stays simple and replaceable.

Delivered on Day 1:

- Config file with strict validation and one clear error per field.
- Routing rules by model alias and request type, with cost ceilings and weights.
- `POST /v1/chat/completions` (stream off and on, SSE passed through), `GET /v1/models`, `GET /healthz`.
- One routing decision record per request, plus one JSON log line per request.
- A mock backend binary with on-demand latency, error rate, hang, recover and token-by-token streaming.
- A small static admin page served by the gateway.

Delivered on Day 2:

- Active health checks per backend on a background task.
- Passive failure tracking per backend using `max_failures`.
- Circuit breakers with closed, open and half-open states, a single probe, and doubling wait up to a cap.
- Latency target rule using the rolling mean latency of the last 20 requests.
- Retries with exponential backoff and jitter on another candidate, only before any byte reaches the client.
- Fallback chain across the healthy candidates, with every skip and attempt recorded.
- Bounded queue with per-key priority, `Retry-After` on overload, and logged wait time.
- Admin status and page with per backend health, breaker state, failures, latency and open count.

Delivered on Day 3:

- Per-key limits from config: requests per minute, tokens per minute and a daily token quota, checked before any backend is picked, with 429, `Retry-After` and a JSON body naming the key, the limit and the reset time.
- Cost tracking per key and per backend: tokens in and out, cost from `cost_per_1k_tokens`, totals since start plus one bucket per UTC day, shown in `/admin/api/status`.
- Prometheus text metrics on `GET /metrics`, written by hand with no extra crate.
- Admin dashboard upgrade: cost per key and backend, key limits, queue bars, per backend requests per minute, error rate, traffic split and the last 20 decisions with a one line reason.
- Chaos scripts under `scripts/` for backend failure, breaker cycle, queue fill and rate limit.
- Multi-stage `Dockerfile` and `docker-compose.yml` with the gateway and three mocks, sample config and healthchecks.

Delivered on Day 4:

- Config hot reload on SIGHUP: validate the file first, apply routes, backends and rate limit keys without a restart, reject a bad file with one log line and keep the running config. In-flight requests keep the config they started with.
- Secrets from the environment only: `ROUTER_API_KEYS`, `ROUTER_ADMIN_PASSWORD` and optional `ROUTER_KEY_<BACKEND_NAME>` for backend API keys. The admin page and its API answer 503 with a clear reason when the admin password is missing.
- Admin session: login sets a signed HttpOnly cookie with an expiry, login tries are limited to 5 per minute per IP with 429 after, logout clears the cookie.
- Structured JSON logs: one line per request, plus one line per config reload and per breaker state change. The request id is echoed in the `X-Request-Id` response header.
- Reliability run script `scripts/load_run.sh` and its saved output `docs/load-run.md`.
- Docker Compose reads secrets from the shell or from a gitignored `.env`, and `.env.example` lists placeholder values.

## 2. Why Rust

- One static binary for the gateway and one for the mock backend. The reviewer copies two files and runs them. No runtime, no interpreter, no dependency install.
- `tokio` plus `axum` handle many open streams at the same time with low memory per connection. A streaming proxy spends most of its life waiting on I/O, which async Rust does cheaply.
- No garbage collector means no latency spikes in the proxy path when a health check or dashboard request allocates.
- The type system and `serde` keep the config schema explicit. Every field is validated by code the compiler checks.
- `reqwest` gives connection timeouts, per-request timeouts and a streaming byte body, which is what the proxy needs.

Trade-off: compile time is longer than Go or Python. The release build is cached after the first run, so this is acceptable for a portfolio project.

## 3. Why in-process state

All state lives in one process: recent routing decisions (ring buffer of 500), route tables with weighted round robin counters, per backend breaker and health state, rolling latency samples, the queue, and later the per-key counters.

- One `docker compose up` starts the gateway with no Redis, Postgres or sidecar. The reviewer installs and runs it in minutes.
- A single node needs no coordination. A breaker state, latency sample or token counter is a plain `Mutex` or atomic. There is no clock skew, no network hop on the hot path, and no split-brain.
- Restarting the gateway resets state. That is acceptable: health, breaker and queue state is short-lived operational data, not billing records of record.

Trade-off: state does not survive a restart and does not share across replicas. Multi-region deployment is out of scope. If the project grows to several gateway replicas, the state layer can move behind a small trait later without changing routing rules or the API.

## 4. Routing decision record

Every chat request produces one `RoutingDecision`. It is stored in the in-process ring buffer (shown on the admin page) and printed as one JSON log line to stdout.

Fields:

| Field | Type | Meaning |
| --- | --- | --- |
| `ts_ms` | number | Time the request started, in epoch milliseconds. |
| `request_id` | string | Request id. The client `X-Request-Id` header wins when it is 1 to 64 chars of `a-z A-Z 0-9 - _ .`; else the gateway makes one (`req-<hex>-<hex>`). Always echoed in the `X-Request-Id` response header. |
| `key` | string | Name of the API key that sent the request, or `unknown` when auth failed. |
| `alias` | string | Model alias from the request body (`model` field). |
| `request_type` | string | `chat`, `long_context` or `tool_use`. |
| `candidates` | list of `{backend, weight}` | Backends of the route with the weight used for selection. |
| `skipped` | list of `{backend, reason}` | Backends not tried before or between attempts, with the reason: `breaker open`, `health check failed`, `half-open probe already in flight`, or `rolling latency N ms is over target M ms`. |
| `attempts` | list of `{backend, outcome, reason, latency_ms, probe}` | Every backend called, in order. `outcome` is `success`, `failed` or `partial` (a stream broke after the first byte). `probe` is true for a half-open probe. |
| `backend` | string or null | Final backend: the one that answered, or the last one tried when all failed. Null when rejected before any attempt. |
| `reason` | string | Why this backend was chosen, or why the request was rejected or failed. |
| `fallbacks_tried` | list of strings | Backends that failed before the final attempt. Its length is the retry count. |
| `retries` | number | Number of retries, equal to the number of failed attempts before the final attempt. |
| `latency_ms` | number | Total time from request start to response end, including queue wait, backoff and streaming. |
| `wait_ms` | number | Time spent waiting in the queue for a concurrency slot. Zero when a slot was free. |
| `prompt_tokens` | number | Prompt tokens counted by the gateway or taken from upstream `usage`. |
| `completion_tokens` | number | Completion tokens from upstream `usage` (non-stream) or counted from SSE content deltas (stream). |
| `total_tokens` | number | `prompt_tokens + completion_tokens`. |
| `cost_usd` | number | `total_tokens / 1000 * cost_per_1k_tokens` of the final backend, rounded to 8 decimals. |
| `status` | number | HTTP status returned to the client. A partial stream failure keeps 200 because headers were already sent. |
| `partial` | bool | True when a stream failed after the first byte reached the client. |
| `rate_limited` | bool | True when the request was rejected with 429 because the key was over a limit. `backend` is null and `attempts` is empty. |

Log line shape (one line per request on stdout):

```json
{"ts_ms":1798724439133,"event":"request","request_id":"req-1a2cc54cc3b-0007","alias":"chat-default","backend":"mock-b","reason":"route=chat, request_type=chat, picked mock-b by weighted round robin (weights: mock-a=3, mock-b=2)","status":200,"ms":33,"wait_ms":0,"retries":0,"partial":false,"tokens":12,"prompt_tokens":4,"completion_tokens":8,"cost_usd":0.006,"skipped":[{"backend":"mock-a","reason":"health check failed"}],"attempts":[{"backend":"mock-b","outcome":"success","reason":"ok","latency_ms":33,"probe":false}],"fallbacks_tried":[]}
```

Rejected requests are logged too: bad auth (401), bad JSON or missing `model` (400), unknown alias (404), no backend available (503), queue full or queue timeout (503), upstream failure on all attempts (502/504), queue overload, stream failure.

## 5. Routing rules

1. The alias must exist in `[[aliases]]`, else 404 with code `model_not_found`.
2. The request type is classified from the body:
   - `tool_use` when `tools` is a non-empty array.
   - `long_context` when the estimated prompt tokens exceed `routing.long_context_tokens`.
   - `chat` otherwise.
   - Prompt tokens are estimated as characters / 4, plus 4 framing characters per message, plus the JSON size of `tools`.
3. The route is looked up by `(alias, request_type)`. If that route does not exist, the route for `(alias, chat)` is used and the reason says it is a fallback. Config validation requires every alias to have a `chat` route.
4. Candidates are the alias backends that fit the route cost ceiling. When `route.weights` is set, only the listed backends take part; when it is empty, all alias backends take part with their own `weight`. Backends over `max_cost_per_1k_tokens` are dropped. If none remain, the request fails with 503 and the reason states the ceiling.
5. Each candidate is checked against its circuit breaker and health state. Open, failed health and busy half-open probes are skipped with a reason. If no candidate is available, the request fails with 503 and the reason lists every backend with its skip reason.
6. Latency target rule (see section 9).
7. Among the remaining eligible candidates, the backend is picked by deterministic smooth weighted round robin: the chosen backend first, then the other eligible candidates in alias order (latency order when every candidate is over the target). With weights 3 and 2 and no other rule active the picks are `a, b, a, b, a, a, b, a, b, a` for 10 requests.
8. Before each attempt the gateway asks the breaker for admission. In half-open state this reserves the single probe for that attempt. If the probe slot was taken by a concurrent request, the backend is skipped and the next candidate in the plan is used.
9. The attempt order is the plan from step 7, limited by `retry.max_attempts`. Retries use the next candidate in the plan; the same backend is not called twice for one request.

## 6. Config schema, field by field

TOML file. Unknown fields are rejected (parse error with line number). Parse errors include the line and column from the TOML parser. Validation errors have the form `config error: <field path>: <message>`, where the field path uses the config key names, for example `routes[0].weights.mock-b: must be between 1 and 1000, got 0`.

### `[server]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `host` | string | Must parse as an IP address, for example `127.0.0.1`. | `server.host` |
| `port` | integer | 1 to 65535. | `server.port` |
| `admin_user` | string | Not empty. | `server.admin_user` |
| `admin_password_env` | string | Upper case env var name (`A-Z`, `0-9`, `_`). The password itself is read from that variable at start and must be at least 8 characters. | `server.admin_password_env` |

### `[auth]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `api_keys_env` | string | Upper case env var name. Value format: `KEY:NAME,KEY:NAME`. Each key is at least 8 characters, names and keys must be unique. Missing variable or bad format stops start. | `auth.api_keys_env` |
| `key_priorities` | table of name to integer | Optional. Priority per key name, 0 to 9. Higher goes first in the queue. Key names use `a-z`, `0-9`, `-`, `_`. Unlisted keys use `limits.default_priority`. | `auth.key_priorities.<name>` |

### `[limits]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `queue_size` | integer | 1 to 100000. Maximum requests waiting for a concurrency slot. | `limits.queue_size` |
| `queue_timeout_ms` | integer | 1 to 600000. Maximum wait in the queue before a 503. | `limits.queue_timeout_ms` |
| `default_priority` | integer | 0 to 9. Priority for a key with no entry in `auth.key_priorities`. | `limits.default_priority` |
| `max_concurrent` | integer | 1 to 100000. Maximum chat requests running at the same time. Extra requests wait in the queue. | `limits.max_concurrent` |

### `[timeouts]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `backend_timeout_ms` | integer | 100 to 600000. Per-attempt timeout to one backend, includes reading the full non-stream body or the whole stream. | `timeouts.backend_timeout_ms` |
| `connect_timeout_ms` | integer | 10 to 60000, and not greater than `backend_timeout_ms`. TCP connect timeout. | `timeouts.connect_timeout_ms` |

### `[retry]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `max_attempts` | integer | 1 to 5. Total backend attempts per request, 1 means no retry. | `retry.max_attempts` |
| `base_backoff_ms` | integer | 0 to 5000, and not greater than `max_backoff_ms`. First backoff delay base. | `retry.base_backoff_ms` |
| `max_backoff_ms` | integer | 0 to 30000. Cap for exponential backoff. | `retry.max_backoff_ms` |

### `[routing]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `long_context_tokens` | integer | 1 to 10000000. Prompt token estimate above this value selects the `long_context` request type. | `routing.long_context_tokens` |

### `[rate_limits]`

Defaults for every key, plus optional per key overrides.

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `requests_per_minute` | integer | 1 to 1000000. Allowed requests per fixed aligned minute window. | `rate_limits.requests_per_minute` |
| `tokens_per_minute` | integer | 1 to 1000000000. Allowed total tokens (prompt plus completion) per minute window. | `rate_limits.tokens_per_minute` |
| `daily_token_quota` | integer | 1 to 1000000000000. Allowed total tokens per UTC day window. | `rate_limits.daily_token_quota` |
| `keys` | table of name to table | Optional. Key name uses `a-z`, `0-9`, `-`, `_`. Each entry has optional `requests_per_minute`, `tokens_per_minute`, `daily_token_quota` with the same ranges. Unset fields use the defaults. | `rate_limits.keys.<name>.<field>` |

### `[[backends]]`, one table per backend, at least one required

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `name` | string | Not empty, only `a-z`, `0-9`, `-`, `_`. Must be unique across backends. | `backends[i].name` |
| `url` | string | `http://` or `https://` URL with a host. No trailing slash needed. | `backends[i].url` |
| `weight` | integer | 1 to 1000. Default weight when a route has no weights. | `backends[i].weight` |
| `cost_per_1k_tokens` | number | Greater than 0 and at most 1000. USD per 1000 tokens. | `backends[i].cost_per_1k_tokens` |
| `health_path` | string | Starts with `/` and has no spaces. Path called by active health checks. | `backends[i].health_path` |
| `health_interval_ms` | integer | 100 to 600000. Time between health checks. | `backends[i].health_interval_ms` |
| `health_timeout_ms` | integer | 10 to 60000. Timeout of one health check. | `backends[i].health_timeout_ms` |
| `max_failures` | integer | 1 to 100. Consecutive failed requests that open the breaker. | `backends[i].max_failures` |
| `open_ms` | integer | 100 to 600000. Time the breaker stays open before half-open probing. The wait can double up to 8 times this value. | `backends[i].open_ms` |

### `[[aliases]]`, one table per model alias, at least one required

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `name` | string | Not empty, unique. This is the `model` value clients send and what `/v1/models` lists. | `aliases[i].name` |
| `backends` | list of strings | At least one name. Every name must exist in `[[backends]]` and appear only once in the list. | `aliases[i].backends[j]` |

### `[[routes]]`, one table per alias and request type, at least one required

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `alias` | string | Must exist in `[[aliases]]`. | `routes[i].alias` |
| `request_type` | string | One of `chat`, `long_context`, `tool_use`. | `routes[i].request_type` (parse error with line) |
| `max_cost_per_1k_tokens` | number | Greater than 0 and at most 1000. Backends above this cost are not candidates. | `routes[i].max_cost_per_1k_tokens` |
| `latency_target_ms` | integer | 1 to 600000. Backends over this rolling latency are skipped when another candidate fits. | `routes[i].latency_target_ms` |
| `weights` | table of name to integer | Optional. Each key must be a backend in this route alias, each value 1 to 1000. When set, only the listed backends are candidates. When empty, all alias backends are candidates with their own `weight`. | `routes[i].weights.<name>` |

Cross-field rules:

- Every `(alias, request_type)` pair appears at most once: `routes[i]: duplicate route ...`.
- Every alias needs a `chat` route: `routes: alias \`x\` has no route with request_type \`chat\``.
- At least one backend, alias and route are required.

## 7. Active health checks

One background task per backend starts with the gateway. It calls `url + health_path` with `health_timeout_ms`, records the result, then sleeps `health_interval_ms`. The first check runs at start.

For each backend the gateway records: last check time (epoch ms), last result (ok or failed), last check latency, consecutive failed checks, and the current breaker state. A check passes when the response status is 2xx, including any 3xx redirect followed by the HTTP client.

Rules:

- A failed health check in closed state opens the breaker at once and the backend is not chosen. The skip reason is `health check failed`.
- A healthy check in closed state clears the health failure count.
- A healthy check in open state does not close the breaker early. It closes only when the open timer has expired, which means that check was the probe.
- A failed check while the open timer has already expired counts as a failed probe and doubles the wait.
- A failed check in half-open state counts as a failed probe and doubles the wait.
- A check that succeeds in half-open state closes the breaker and resets the counters.

## 8. Circuit breaker state machine

Each backend has one breaker: `closed`, `open` or `half-open`.

```
                 passive failures reach max_failures
                 or a health check fails
        +--------+  ----------------------------------->  +------+
        | closed |                                        | open |
        +--------+  <-----------------------------------  +------+
             ^        half-open probe succeeds                 |
             |        (breaker closes, counters reset)        | open_ms elapsed
             |                                                v
             |        probe fails: reopen, wait doubles  +-----------+
             +----------------------------------------  | half-open |
                                                       +-----------+
```

- Closed: requests flow. Each failed request adds one to the passive failure count. A successful request resets that count to zero. When the count reaches `max_failures`, the breaker opens.
- Open: every request skips the backend with reason `breaker open` (or `health check failed` when the last health check failed). The request that opens the breaker is still recorded. When `open_ms` has passed, the next check, health check or request moves the breaker to half-open.
- Half-open: exactly one probe is allowed. For a request, the probe is one normal request, marked `probe: true` in the decision record. Concurrent requests skip the backend with reason `half-open probe already in flight`. For the health loop, the probe is the next health check.
- Probe success closes the breaker, resets the passive and health failure counts, and resets the wait to `open_ms`.
- Probe failure opens the breaker again and doubles the wait: `open_ms`, `2 * open_ms`, `4 * open_ms`, up to a cap of `8 * open_ms`. Each opening adds one to `breaker_opens`, which the admin page shows as the open count.
- A successful request in closed state does not reduce the wait; only a closed breaker resets it when the probe succeeds.
- A successful request records its latency in the rolling window. A failed request does not.

The breaker is a process local state. State stays in one `Mutex` per backend, so transitions are atomic with respect to concurrent requests and health checks.

## 9. Latency target rule

The gateway keeps the last 20 request latencies per backend (successful requests) and uses the mean, not p95. The health check latency is used only until the first request sample exists. Samples older than the last 20 are dropped.

For a route with `latency_target_ms`:

- A candidate whose rolling mean latency is above the target is skipped with reason `rolling latency N ms is over target M ms`, as long as at least one available candidate is at or under the target.
- If every available candidate is over the target, none is skipped. The gateway picks the candidate with the lowest rolling latency (ties go to alias order) and says so in the reason: `all candidates are over the latency target M ms, picked lowest latency N ms`. The rest of the plan follows in latency order.
- A backend with no request samples and no health check latency counts as 0 ms and is not over the target.

## 10. Retries, backoff and fallback chain

The plan from routing lists the chosen backend first, then the other eligible candidates in order.

- Each attempt is a single HTTP request to one backend with the gateway timeout. The request is copied to the next candidate unchanged.
- A retry is safe only while no byte of the response has been sent to the client. The gateway sends nothing to the client until an attempt returns a 2xx response with its first body available. For streaming, the response starts only after the upstream accepts the request and returns 2xx.
- For non-stream requests the gateway reads the full upstream body before it replies, so a body read failure can still retry the next candidate.
- Retryable failures: connect or transport error, timeout, response body error before any byte is sent, upstream status 429 or any 5xx. Other 4xx responses are returned to the client with the upstream status and are not retried.
- Backoff between attempts: `min(base_backoff_ms * 2^(attempt - 1), max_backoff_ms)` with full jitter, a random wait from 0 to that delay. `base_backoff_ms = 0` means no wait.
- `retry.max_attempts` counts HTTP attempts, not skips. A backend skipped at admission does not use an attempt.
- Fallback chain: if the chosen backend fails, the next candidate in the plan is tried, and so on until success, `max_attempts`, or the end of the plan. Every call is recorded in `attempts` with its own reason and latency; `fallbacks_tried` lists the failed backends before the final attempt; `retries` is its length.
- When every attempt fails, the client gets 502 (or 504 after a timeout) with code `backend_failed` and a message that names every backend and its reason, for example `all backends failed for alias chat-default: mock-a: upstream returned status 500; mock-b: upstream returned status 500`.
- Before the first byte of a stream, a failure is handled like any other failure and can retry another candidate.

## 11. Streaming safety and partial failures

Once the first streamed byte has been sent to the client, the request is committed:

- The gateway never retries and never calls another backend for that request.
- If the upstream stream breaks, the gateway stops reading, records the attempt with `outcome: "partial"`, sets `partial: true` on the decision, keeps status 200 because headers were already sent, and adds the failure to `reason`.
- The client receives one last SSE event before the stream ends: `data: {"error":{"message":"backend \`mock-a\` stream failed after the first byte: ...","type":"upstream_error","code":"partial_failure"}}`.
- If the client closes the stream early, the decision is also recorded once as `partial` with reason `stream ended before the upstream finished`.
- The concurrency slot is held for the whole stream and released when the stream ends.

The safety predicate lives in `resilience::should_retry(bytes_sent, attempts_made, max_attempts, has_next)`. Retrying is allowed only when `bytes_sent` is false, attempts remain and a next candidate exists.

## 12. Queue policy

Before any backend call, a request must take a concurrency slot. At most `limits.max_concurrent` chat requests run at the same time. Extra requests wait in a bounded in-process queue.

- Priority comes from `auth.key_priorities[key name]`, else `limits.default_priority`. Higher number runs first.
- Requests with the same priority run in arrival order (FIFO).
- When a slot frees, the highest priority waiter gets it. A waiter whose receiver has already given up is skipped.
- Queue full: if `queue_size` requests are already waiting, the new request gets 503 with code `queue_full`, a JSON body naming the queue size, and `Retry-After: 1 + queue_timeout_ms / 1000` seconds.
- Queue timeout: a waiting request that gets no slot within `queue_timeout_ms` leaves the queue and gets 503 with code `queue_timeout`, the wait time in the message, and the same `Retry-After`.
- The queue rejections are closed early, before any backend attempt, and are written to the decision log with `wait_ms` and no attempts.
- A request that waits records its wait in `wait_ms` in the decision record and the JSON log line. `latency_ms` includes the wait.
- A slot is held until the reply is complete: until the non-stream body is read, or until a stream ends or is dropped.

## 13. HTTP API

| Method and path | Auth | Response |
| --- | --- | --- |
| `GET /healthz` | none | `{"status":"ok","service":"model-router-gateway"}` |
| `POST /admin/api/login` | JSON `{user, password}` | Checks credentials and sets the signed `router_admin` cookie. 401 on wrong credentials, 429 with `Retry-After` after 5 tries per IP in a minute, 503 when the admin password env var is missing. |
| `POST /admin/api/logout` | none | Clears the `router_admin` cookie with `Max-Age=0`. |
| `GET /metrics` | none | Prometheus text format metrics (section 20). |
| `GET /v1/models` | `Authorization: Bearer <api key>` | OpenAI style model list; ids are alias names. |
| `POST /v1/chat/completions` | `Authorization: Bearer <api key>` | OpenAI chat-completions JSON, or SSE when `stream: true`. |
| `GET /admin` | none for the static page | Login form; data comes from `/admin/api/status`. |
| `GET /admin/api/status` | `router_admin` session cookie | Config generation, uptime, aliases, routes, per backend health and breaker state, stats, limits, usage, queue state, recent decisions. 401 without a valid cookie, 503 when the admin password env var is missing. |

Errors use `{"error":{"message":...,"type":"invalid_request_error","code":...}}` with codes `invalid_api_key`, `invalid_request`, `model_not_found`, `no_backend`, `queue_full`, `queue_timeout`, `backend_failed`, `upstream_error`, `upstream_timeout`. Queue responses also carry `Retry-After`. Rate limited responses use `type: rate_limit_error`, `code: rate_limited` and the fields in section 18, with `Retry-After`.

Streaming: the gateway passes upstream SSE bytes through unchanged and parses `data:` events as they pass to count completion tokens (one per non-empty `delta.content` or `delta.tool_calls`). If the stream includes a usage chunk, its `completion_tokens` wins. The decision and log line are written when the stream ends, breaks or is closed.

## 14. Admin status

`GET /admin/api/status` returns a `backends` array in config order. Each entry has:

| Field | Meaning |
| --- | --- |
| `name` | Backend name. |
| `state` | `closed`, `open` or `half-open`. |
| `failures` | Consecutive failed requests (passive count). |
| `max_failures` | Threshold that opens the breaker. |
| `health_failures` | Consecutive failed health checks. |
| `breaker_opens` | Number of times the breaker opened. |
| `last_check_ms` | Time of the last health check in epoch ms, or null. |
| `last_check_ok` | Result of the last health check, or null. |
| `last_check_latency_ms` | Latency of the last health check, or null. |
| `rolling_latency_ms` | Rolling mean latency used by the latency target rule. |
| `latency_samples` | Number of request samples in the rolling window (0 to 20). |
| `open_remaining_ms` | Time left while open. Zero otherwise. |
| `probe_in_flight` | True while a half-open probe is running. |

The response also has:

- `stats`: last 60 seconds of traffic. `window_s` is 60, `requests_in_window` is the decision count, and `backends` holds one entry per backend in config order with `name`, `requests_per_minute` (attempts in the last minute), `errors`, `error_rate`, `traffic_share` (share of successful 200 non-partial requests) and `avg_latency_ms`.
- `limits`: one entry per configured or seen key with `key`, `limits` (`requests_per_minute`, `tokens_per_minute`, `daily_token_quota`), `used_requests`, `used_tokens`, `used_daily_tokens`, `minute_reset_at_ms` and `day_reset_at_ms`.
- `usage`: `since_start`, `by_key`, `by_backend` and `days`, each with `requests`, `tokens_in`, `tokens_out`, `cost_usd`. `by_key` entries add `key`, `by_backend` entries add `backend`, `days` entries add `day` as `YYYY-MM-DD` in UTC.
- `queue` (`active`, `waiting`, `max_concurrent`, `queue_size`) and `decisions` with the fields from section 4.

Each backend entry also has `health_failures_total`, the count of failed health checks since start. They are not reset when the breaker closes.

The admin page shows plain tables and simple CSS bars: queue depth, backends (state, latency, requests per minute, error rate, traffic split), last minute traffic bars, cost and tokens per key, per backend and per UTC day, key limits, the last 20 requests (newest first) with the routing reason on one line, and the routes.

## 15. Mock backend binary

`mock-backend` listens on `127.0.0.1` and speaks the same chat-completions shape.

Flags: `--name`, `--port`, `--latency-ms`, `--error-rate` (0.0 to 1.0), `--hang`, `--recover-after-ms`, `--chunk-ms` (delay between stream tokens), `--words` (tokens per reply, 1 to 64), `--fail-after-chunks` (break the stream after N content chunks).

Endpoints:

- `GET /health` returns 200, or 503 while `hang` is true.
- `POST /v1/chat/completions` returns a reply where every word is one token. With `stream: true` it sends one SSE chunk per token, then a finish chunk, an optional usage chunk when `stream_options.include_usage` is true, then `data: [DONE]`. With `fail_after_chunks = N` it sends N content chunks and then aborts the stream with an error.
- `GET /v1/models` lists one mock model.
- `GET /control` returns current state: `latency_ms`, `error_rate`, `hang`, `chunk_ms`, `words_per_reply`, `fail_after_chunks`, `requests`.
- `POST /control` changes any of those fields, for example `{"hang":true}`, `{"latency_ms":500,"error_rate":0.5}`, `{"error_rate":1.0}` or `{"fail_after_chunks":2}`. A hung request waits until `hang` is false, then continues. Bad values return 400.
- `POST /control/recover` clears failure modes: `hang=false`, `error_rate=0.0`, `fail_after_chunks` cleared.

`--hang` with `--recover-after-ms N` makes the backend hang at start and recover by itself after N ms. Tests and chaos scripts call `/control` to fail, slow down, break streams or recover a backend without a restart.

## 16. Module map

| File | Role |
| --- | --- |
| `src/config.rs` | Config structs, TOML parsing, every field rule and error message. |
| `src/auth.rs` | API key parsing, env secret resolution, key lookup. |
| `src/resilience.rs` | Breaker state machine, health results, rolling latency, retry safety and backoff helpers, backend snapshots. |
| `src/health.rs` | Background active health check loop for one backend. |
| `src/queue.rs` | Bounded concurrency slots with priority queue and wait timeout. |
| `src/router.rs` | Request classification, token estimate, candidate build, breaker and latency filters, weighted round robin. |
| `src/decision.rs` | Decision record, request log line, `log_event` for reload and breaker lines, bounded in-process decision log. |
| `src/session.rs` | SHA-256 and HMAC-SHA256, signed admin session cookie, cookie parsing, login rate limiter. |
| `src/limits.rs` | Per key rate limit windows (requests, tokens, daily quota) with an injectable clock. |
| `src/usage.rs` | Cost and token totals by key, by backend and by UTC day. |
| `src/metrics.rs` | Hand written Prometheus text metrics registry and render. |
| `src/server.rs` | Axum app, API handlers, limit check, queue, retry and fallback loop, proxy and SSE pass-through, admin and metrics endpoints. |
| `src/mock.rs` | Mock backend app, control endpoints, streaming generator and stream failure mode. |
| `src/bin/gateway.rs` | Gateway entry point and argument parsing. |
| `src/bin/mock_backend.rs` | Mock backend entry point and flag parsing. |
| `static/` | Admin page (plain HTML, CSS, small JS), embedded into the binary. |

## 17. Logging

Request logs are one JSON object per line on stdout; startup messages go to stderr. Each line has `ts_ms`, `event`, `request_id`, `key`, `alias`, `backend`, `reason`, `status`, `ms`, `wait_ms`, `retries`, `partial`, `rate_limited`, `tokens`, `prompt_tokens`, `completion_tokens`, `cost_usd`, `skipped`, `attempts` and `fallbacks_tried`. The gateway keeps the last 500 decisions in memory for the admin page.

## 18. Limit rules

Each API key has three limits: `requests_per_minute`, `tokens_per_minute` and `daily_token_quota`. Values come from `[rate_limits]` defaults, overridden per key name by `[rate_limits.keys.<name>]`. Limits apply to the key name from `ROUTER_API_KEYS` (for example `dev` or `batch`), not to the secret key value.

The limit check runs after auth, JSON parse, alias read, request classification and prompt estimate, and before routing (`Router::choose`) and before the queue. A rejected request never reaches a backend and never takes a concurrency slot.

Window arithmetic is fixed and aligned, in epoch milliseconds (UTC):

- Minute window: `index = now_ms / 60000`. Counts reset when `now_ms / 60000` changes. Reset time is `(index + 1) * 60000`.
- Day window: `index = now_ms / 86400000`. Counts reset at 00:00 UTC. Reset time is `(index + 1) * 86400000`.
- `Retry-After` in seconds: `ceil((reset_at_ms - now_ms) / 1000)`, at least 1.

Every `Limiter` method takes `now_ms` as a parameter, so tests use any clock without sleeping.

Check order and counting:

1. `requests_per_minute`: reject when `requests this minute >= limit`.
2. `tokens_per_minute`: reject when `tokens this minute >= limit`.
3. `daily_token_quota`: reject when `tokens this UTC day >= limit`.
4. When all pass, the request count for this minute goes up by one.

Tokens are debited when the request finishes with status 200, through `Limiter::record_tokens`: total tokens (prompt plus partial stream tokens) go to the minute and day counters. A request that fails or is rate limited counts no tokens. A rejected request does not take a request slot.

Response on rejection, HTTP 429:

- Header `Retry-After: <seconds>`.
- Body `{"error":{"message":"key `<key>` is over its <limit> limit (<value text>, used <used>); resets at <reset_at_ms> ms (in <retry_after> s)","type":"rate_limit_error","code":"rate_limited","key":"<key>","limit":"requests_per_minute|tokens_per_minute|daily_token_quota","limit_value":<n>,"used":<n>,"window":"minute|day","reset_at_ms":<ms>,"retry_after":<seconds>}}`.
- Decision record: `status: 429`, `rate_limited: true`, `key` set, `backend: null`, `attempts: []`, `candidates: []`, `reason` equal to the message above. The JSON log line has `"rate_limited":true`.
- Metric `router_rate_limited_total{key,limit}` goes up by one.

Limits are checked in memory. A restart clears the counters.

## 19. Cost model

Token counts:

- Prompt tokens: `prompt_tokens` from the upstream `usage` when present, else the gateway estimate from the request body (characters / 4 plus message framing plus tool JSON size, at least 1).
- Completion tokens: upstream `usage.completion_tokens` when present, else tokens counted from the response (one per non-empty SSE content or tool call delta for streams, characters / 4 for non-stream bodies).
- Total tokens: prompt plus completion.

Cost per request: `round8(total_tokens / 1000 * cost_per_1k_tokens)` where `cost_per_1k_tokens` is the final backend's value. Failures and rejections cost 0.

`UsageTracker::record(ts_ms, key, backend, tokens_in, tokens_out, cost_usd)` runs once per finished request with status 200 (including partial streams) and updates three maps:

- `by_key[key]`
- `by_backend[backend]`
- `by_day[YYYY-MM-DD]` with the day from `ts_ms` in UTC

Each entry keeps `requests`, `tokens_in`, `tokens_out`, `cost_usd`; costs are rounded to 8 decimals on each add. `since_start` is the sum over keys. The snapshot is returned as `usage` in `/admin/api/status`. Totals are in memory and restart at zero.

## 20. Metrics

`GET /metrics` returns Prometheus text exposition format (`text/plain; version=0.0.4; charset=utf-8`) with no auth. The registry is in `src/metrics.rs`. HELP and TYPE lines are always printed, even before any sample exists.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `router_requests_total` | counter | `route`, `backend`, `status` | Finished chat requests by alias, final backend (`none` when rejected) and HTTP status. |
| `router_request_duration_seconds` | histogram | `route` | Request time from start to response end in seconds. Buckets: 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30. |
| `router_tokens_total` | counter | `key`, `backend`, `kind` | Tokens for finished 200 requests, `kind` is `prompt` or `completion`. |
| `router_cost_usd_total` | counter | `key`, `backend` | Cost in USD for finished 200 requests. |
| `router_breaker_state` | gauge | `backend` | 0 closed, 1 half-open, 2 open, read from the breaker snapshot at scrape time. |
| `router_breaker_opens_total` | counter | `backend` | Times the breaker opened, from the breaker snapshot. |
| `router_health_check_failures_total` | counter | `backend` | Failed active health checks since start. Never resets. |
| `router_queue_depth` | gauge | `state` | `active` running requests and `waiting` queued requests, read at scrape time. |
| `router_queue_wait_seconds` | histogram | none | Time in seconds a request waited for a concurrency slot. Buckets: 0, 0.01, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5. |
| `router_retries_total` | counter | `route`, `backend` | Failed attempts before the final attempt, by route and failed backend (`fallbacks_tried`). |
| `router_rate_limited_total` | counter | `key`, `limit` | Requests rejected with 429 by key and limit name. |

Counters for a request move when the decision is emitted: after the reply body is read for non-stream requests, or when the stream ends, breaks or is closed for streams. Queue rejection and rate limit decisions move the counters at once. Label values are escaped for backslash, double quote and newline.

## 21. Config hot reload

On `SIGHUP` the gateway reads the config file it started with (`--config` or `ROUTER_CONFIG`), validates it with the same rules as start, and applies it to the next request. No restart and no dropped connections.

- What is rebuilt: routes, aliases, backends, backend URLs, timeouts, retry settings, routing thresholds and rate limit defaults and key overrides. Rate limit counters, usage totals, metrics, decision history, admin sessions and queue capacity stay as they are.
- The new config becomes a new `RuntimeConfig` with generation N+1 in an `RwLock<Arc<RuntimeConfig>>`. Each request takes one snapshot at the start and uses that snapshot for routing, backend URLs, backend keys, timeouts, retry settings and limit values. An in-flight request keeps the snapshot it started with, so a reload never changes it.
- A new router and backend registry are built for the new generation. Old health tasks stop when the generation changes; new health tasks start for the new backends.
- Invalid file (bad TOML or a failed field rule): the running config stays. The gateway writes one JSON log line with `event: config_reload`, `result: rejected`, the current `generation`, the `path` and the `reason`, then keeps serving. The error is also returned to the caller of `AppState::reload`.
- Valid file: one JSON log line with `event: config_reload`, `result: applied`, the new `generation`, `path`, `backends`, `aliases` and `routes` counts.
- If the gateway was built without a config path (`AppState::new` in tests), `reload()` returns an error and does nothing. `AppState::reload_from(path)` always takes an explicit path.
- `config_generation` is shown in `/admin/api/status` and in the admin page header.

The signal handler lives in `src/bin/gateway.rs` (`tokio::signal::unix::signal(SignalKind::hangup())`). Send it by hand with `kill -HUP <gateway pid>`.

## 22. Secrets from the environment

No secret is stored in a committed file. `config/router.toml` names the environment variables; it never holds their values.

| Environment variable | Required | Used for |
| --- | --- | --- |
| Variable named by `auth.api_keys_env` (sample: `ROUTER_API_KEYS`) | Yes | Client API keys, `KEY:NAME` pairs. Missing or invalid stops start. |
| Variable named by `server.admin_password_env` (sample: `ROUTER_ADMIN_PASSWORD`) | No | Admin page password, at least 8 characters. When missing or short, the gateway still serves `/v1/*`, `/healthz` and `/metrics`, but `/admin`, `/admin/api/login`, `/admin/api/logout` and `/admin/api/status` answer 503 with the reason `admin is disabled: environment variable \`ROUTER_ADMIN_PASSWORD\` is not set or is shorter than 8 characters`. |
| `ROUTER_KEY_<BACKEND_NAME>` for each backend (name upper case, `-` changed to `_`, for example `ROUTER_KEY_MOCK_A`) | No | Optional backend API key. When set, the gateway sends `Authorization: Bearer <value>` to that backend on chat requests. When unset, no Authorization header is added. Read at start and at each reload. |

`docker-compose.yml` passes `ROUTER_API_KEYS`, `ROUTER_ADMIN_PASSWORD` and the three `ROUTER_KEY_*` values from the shell or from `.env` in the repo root. `.env` is gitignored; `.env.example` lists placeholder values. Copy it with `cp .env.example .env` and set real values before `docker compose up --build`.

## 23. Admin session

- `POST /admin/api/login` takes `{user, password}` and compares both with the configured `server.admin_user` and the env admin password using constant time comparison.
- On success the response sets `router_admin=<v1>.<expiry_unix_s>.<hex HMAC-SHA256>; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=28800`. The default lifetime is 8 hours (28800 s). `Expires` is not sent; `Max-Age` carries the expiry.
- The signature is HMAC-SHA256 over `v1.<expiry>` with a per-process key (SHA-256 of the admin password, start time and process id). A restart invalidates old cookies. The HTTP layer is plain HTTP, so the cookie is not marked `Secure`; put TLS in front in a real deployment.
- Every admin API call checks the cookie: format, expiry (`expiry > now`) and signature in constant time. No cookie, a tampered cookie or an expired cookie gets 401 with code `unauthorized`.
- `POST /admin/api/logout` answers 200 and sets `router_admin=; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=0`.
- Login rate limit: `LoginLimiter` counts tries per client IP in the current aligned minute window. The first 5 tries get the normal answer (200 or 401). The 6th and later tries in that minute get 429 with `Retry-After` (seconds to the next minute) and error code `too_many_attempts`, even with the right password. A new minute starts a fresh count. Counters are in memory per process.
- The admin page JavaScript posts to `/admin/api/login`, then loads `/admin/api/status` with the cookie; it no longer stores credentials in `sessionStorage` and no longer sends Basic auth.

## 24. Structured logs

All log lines go to stdout, one JSON object per line. Startup text goes to stderr.

Request line (`event: request`), one per chat request, including rejected ones:

| Field | Meaning |
| --- | --- |
| `ts_ms` | Time the line was written, epoch milliseconds. |
| `request_id` | Request id, also echoed in the `X-Request-Id` response header. |
| `key` | API key name, or `unknown` when auth failed. |
| `route` | Alias used (same value as `alias`). |
| `alias`, `request_type` | Model alias and classified request type. |
| `backend` | Final backend, or null. |
| `attempts` | List of `{backend, outcome, reason, latency_ms, probe}`. |
| `retries` | Failed attempts before the final attempt. |
| `fallbacks_tried` | Backends that failed before the final attempt. |
| `status` | HTTP status returned to the client. |
| `tokens`, `prompt_tokens`, `completion_tokens` | Token counts. |
| `cost_usd` | Cost of the request. |
| `latency_ms` | Total time from request start to response end in ms. |
| `reason` | Routing reason or rejection reason. |
| `wait_ms`, `partial`, `rate_limited`, `skipped` | Queue wait, partial stream flag, limit flag, skipped backends. |

Other events:

- `event: config_reload`: `result` (`applied` or `rejected`), `generation`, `path`; on apply `backends`, `aliases`, `routes`; on reject `reason`. One line per SIGHUP, or per `reload` call.
- `event: breaker_change`: `backend`, `from`, `to` (`closed`, `open`, `half-open`), `reason` (`request failures reached max_failures`, `probe failed`, `probe succeeded`, `health check failed`, `health check probe ok`, `open wait elapsed`, `health check ok after open wait`), `breaker_opens`. One line per state change.

Log lines are covered by tests that run the real gateway binary and read its stdout: `tests/day4_logs.rs`.
