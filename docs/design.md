# Design: Model Router Gateway, Day 1

## 1. What this service is

The gateway sits between clients that speak the OpenAI chat-completions API and a set of model backends. It owns routing, health tracking, fallbacks, circuit breakers, retries, queueing, per-key limits, cost accounting and the admin view. The backend stays simple and replaceable.

Day 1 delivers the foundation:

- Config file with strict validation and one clear error per field.
- Routing rules by model alias and request type, with cost ceilings and weights.
- `POST /v1/chat/completions` (stream off and on, SSE passed through), `GET /v1/models`, `GET /healthz`.
- One routing decision record per request, plus one JSON log line per request.
- A mock backend binary with on-demand latency, error rate, hang, recover and token-by-token streaming.
- A small static admin page served by the gateway.

Days 2 to 5 add active and passive health checks, circuit breakers with half-open probes, retries with backoff, fallback chains, the bounded priority queue with overload responses, per-key rate limits and quotas, the full dashboard with charts, Prometheus metrics, tests that drive the mock control endpoints, and the Docker and Docker Compose package.

## 2. Why Rust

- One static binary for the gateway and one for the mock backend. The reviewer copies two files and runs them. No runtime, no interpreter, no dependency install.
- `tokio` plus `axum` handle many open streams at the same time with low memory per connection. A streaming proxy spends most of its life waiting on I/O, which async Rust does cheaply.
- No garbage collector means no latency spikes in the proxy path when a health check or dashboard request allocates.
- The type system and `serde` keep the config schema explicit. Every field is validated by code the compiler checks.
- `reqwest` gives connection timeouts, per-request timeouts and a streaming byte body, which is what the proxy needs.

Trade-off: compile time is longer than Go or Python. The release build is cached after the first run, so this is acceptable for a portfolio project.

## 3. Why in-process state

All state lives in one process: recent routing decisions (ring buffer of 500), route tables with weighted round robin counters, and later the breaker states, health status, queues and per-key counters.

- One `docker compose up` starts the gateway with no Redis, Postgres or sidecar. The reviewer installs and runs it in minutes.
- A single node needs no coordination. A breaker state or token counter is a plain `Mutex` or atomic. There is no clock skew, no network hop on the hot path, and no split-brain.
- Restarting the gateway resets state. That is acceptable: state is short-lived operational data, not billing records of record.

Trade-off: state does not survive a restart and does not share across replicas. Multi-region deployment is out of scope. If the project grows to several gateway replicas, the state layer can move behind a small trait later without changing routing rules or the API.

## 4. Routing decision record

Every chat request produces one `RoutingDecision`. It is stored in the in-process ring buffer (shown on the admin page) and printed as one JSON log line to stdout.

Fields:

| Field | Type | Meaning |
| --- | --- | --- |
| `request_id` | string | Unique id for this request, also sent as `x-request-id`. |
| `alias` | string | Model alias from the request body (`model` field). |
| `request_type` | string | `chat`, `long_context` or `tool_use`. |
| `candidates` | list of `{backend, weight}` | Backends that fit the route cost ceiling, in alias order, with the weight used for selection. |
| `backend` | string or null | Chosen backend. Null when rejected before routing. |
| `reason` | string | Why this backend was chosen, or why the request was rejected. |
| `fallbacks_tried` | list of strings | Backends tried and failed before the final one. Empty on Day 1; filled from Day 3. |
| `latency_ms` | number | Time from request start to response end, including streaming. |
| `prompt_tokens` | number | Prompt tokens counted by the gateway or taken from upstream `usage`. |
| `completion_tokens` | number | Completion tokens from upstream `usage` (non-stream) or counted from SSE content deltas (stream). |
| `total_tokens` | number | `prompt_tokens + completion_tokens`. |
| `cost_usd` | number | `total_tokens / 1000 * cost_per_1k_tokens` of the chosen backend, rounded to 8 decimals. |
| `status` | number | HTTP status returned to the client. |

Log line shape (one line per request on stdout):

```json
{"ts_ms":1767225600000,"event":"request","request_id":"req-199a2c40b10-0001","alias":"chat-default","backend":"mock-a","reason":"route=chat, request_type=chat, picked mock-a by weighted round robin (weights: mock-a=3, mock-b=2)","status":200,"ms":63,"tokens":17,"prompt_tokens":12,"completion_tokens":5,"cost_usd":0.0034}
```

Rejected requests are logged too: bad auth (401), bad JSON or missing `model` (400), unknown alias (404), no backend under the cost ceiling (503), upstream failure (502/504). For these, `backend` is null and `reason` says what failed.

## 5. Routing rules on Day 1

1. The alias must exist in `[[aliases]]`, else 404 with code `model_not_found`.
2. The request type is classified from the body:
   - `tool_use` when `tools` is a non-empty array.
   - `long_context` when the estimated prompt tokens exceed `routing.long_context_tokens`.
   - `chat` otherwise.
   - Prompt tokens are estimated as characters / 4, plus 4 framing characters per message, plus the JSON size of `tools`.
3. The route is looked up by `(alias, request_type)`. If that route does not exist, the route for `(alias, chat)` is used and the reason says it is a fallback. Config validation requires every alias to have a `chat` route.
4. Candidates are the alias backends with `cost_per_1k_tokens <= route.max_cost_per_1k_tokens`. Backends above the ceiling are dropped. If none remain, the request fails with 503 and the reason states the ceiling.
5. When `route.weights` is set, only the backends listed in it take part, each with its route weight. When `route.weights` is empty, every alias backend takes part with its own `weight`.
6. The backend is picked by deterministic smooth weighted round robin over the candidates. With weights 3 and 2 the picks are `a, b, a, b, a, a, b, a, b, a` for 10 requests: 6 and 4. Determinism makes the rule easy to test.
7. The request is sent to the chosen backend with the gateway timeout. Day 1 makes one attempt. Retries, fallback chains and breaker checks plug in at this point on Days 2 and 3.
8. Failures before a response headers success (connect error, timeout) return 502 or 504. A non-2xx upstream response is passed back with the same status. All outcomes are recorded.

Latency targets and breaker fields are in the config schema now and are enforced starting Day 2, when health and latency samples exist.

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

### `[limits]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `queue_size` | integer | 1 to 100000. Maximum waiting requests when the queue lands on Day 4. | `limits.queue_size` |
| `queue_timeout_ms` | integer | 1 to 600000. Maximum wait in the queue. | `limits.queue_timeout_ms` |
| `default_priority` | integer | 0 to 9. Priority for a request whose key has no priority set. Higher runs first. | `limits.default_priority` |

### `[timeouts]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `backend_timeout_ms` | integer | 100 to 600000. Per-request timeout to one backend, includes the full stream. | `timeouts.backend_timeout_ms` |
| `connect_timeout_ms` | integer | 10 to 60000, and not greater than `backend_timeout_ms`. TCP connect timeout. | `timeouts.connect_timeout_ms` |

### `[retry]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `max_attempts` | integer | 1 to 5. Total attempts per request, 1 means no retry. | `retry.max_attempts` |
| `base_backoff_ms` | integer | 0 to 5000, and not greater than `max_backoff_ms`. | `retry.base_backoff_ms` |
| `max_backoff_ms` | integer | 0 to 30000. Cap for exponential backoff. | `retry.max_backoff_ms` |

### `[routing]`

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `long_context_tokens` | integer | 1 to 10000000. Prompt token estimate above this value selects the `long_context` request type. | `routing.long_context_tokens` |

### `[[backends]]`, one table per backend, at least one required

| Field | Type | Rule | Error names |
| --- | --- | --- | --- |
| `name` | string | Not empty, only `a-z`, `0-9`, `-`, `_`. Must be unique across backends. | `backends[i].name` |
| `url` | string | `http://` or `https://` URL with a host. No trailing slash needed. | `backends[i].url` |
| `weight` | integer | 1 to 1000. Default weight when a route has no override. | `backends[i].weight` |
| `cost_per_1k_tokens` | number | Greater than 0 and at most 1000. USD per 1000 tokens. | `backends[i].cost_per_1k_tokens` |
| `health_path` | string | Starts with `/` and has no spaces. Used by active health checks from Day 2. | `backends[i].health_path` |
| `health_interval_ms` | integer | 100 to 600000. Time between health checks. | `backends[i].health_interval_ms` |
| `health_timeout_ms` | integer | 10 to 60000. Timeout of one health check. | `backends[i].health_timeout_ms` |
| `max_failures` | integer | 1 to 100. Consecutive failures that open the breaker. | `backends[i].max_failures` |
| `open_ms` | integer | 100 to 600000. Time the breaker stays open before half-open probing. | `backends[i].open_ms` |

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
| `latency_target_ms` | integer | 1 to 600000. Routing uses it from Day 2. | `routes[i].latency_target_ms` |
| `weights` | table of name to integer | Optional. Each key must be a backend in this route alias, each value 1 to 1000. When set, only the listed backends are candidates for this route. When empty, all alias backends are candidates with their own `weight`. | `routes[i].weights.<name>` |

Cross-field rules:

- Every `(alias, request_type)` pair appears at most once: `routes[i]: duplicate route ...`.
- Every alias needs a `chat` route: `routes: alias \`x\` has no route with request_type \`chat\``.
- At least one backend, alias and route are required.

## 7. HTTP API

| Method and path | Auth | Response |
| --- | --- | --- |
| `GET /healthz` | none | `{"status":"ok","service":"model-router-gateway"}` |
| `GET /v1/models` | `Authorization: Bearer <api key>` | OpenAI style model list; ids are alias names. |
| `POST /v1/chat/completions` | `Authorization: Bearer <api key>` | OpenAI chat-completions JSON, or SSE when `stream: true`. |
| `GET /admin` | none for the static page | Login form; data comes from `/admin/api/status`. |
| `GET /admin/api/status` | HTTP Basic, `admin_user` + env password | Uptime, aliases, routes, recent decisions. |

Errors use `{"error":{"message":...,"type":"invalid_request_error","code":...}}` with codes `invalid_api_key`, `invalid_request`, `model_not_found`, `no_backend`, `upstream_error`, `upstream_timeout`.

Streaming: the gateway passes upstream SSE bytes through unchanged and parses `data:` events as they pass to count completion tokens (one per non-empty `delta.content` or `delta.tool_calls`). If the stream includes a usage chunk, its `completion_tokens` wins. The decision and log line are written when the stream ends.

## 8. Mock backend binary

`mock-backend` listens on `127.0.0.1` and speaks the same chat-completions shape.

Flags: `--name`, `--port`, `--latency-ms`, `--error-rate` (0.0 to 1.0), `--hang`, `--recover-after-ms`, `--chunk-ms` (delay between stream tokens), `--words` (tokens per reply, 1 to 64).

Endpoints:

- `GET /health` returns 200, or 503 while `hang` is true. Health checks on Day 2 can use it.
- `POST /v1/chat/completions` returns a reply where every word is one token. With `stream: true` it sends one SSE chunk per token, then a finish chunk, an optional usage chunk when `stream_options.include_usage` is true, then `data: [DONE]`.
- `GET /v1/models` lists one mock model.
- `GET /control` returns current state: `latency_ms`, `error_rate`, `hang`, `chunk_ms`, `words_per_reply`, `requests`.
- `POST /control` changes any of those fields, for example `{"hang":true}` or `{"latency_ms":500,"error_rate":0.5}`. A hung request waits until `hang` is false, then continues. Bad values return 400.
- `POST /control/recover` clears failure modes: `hang=false`, `error_rate=0.0`.

`--hang` with `--recover-after-ms N` makes the backend hang at start and recover by itself after N ms. Chaos tests on later days can call `/control` to fail, slow down or recover a backend without a restart.

## 9. Module map

| File | Role |
| --- | --- |
| `src/config.rs` | Config structs, TOML parsing, every field rule and error message. |
| `src/auth.rs` | API key parsing, env secret resolution, key lookup. |
| `src/router.rs` | Request classification, token estimate, candidate build, weighted round robin. |
| `src/decision.rs` | Decision record, log line, bounded in-process decision log. |
| `src/server.rs` | Axum app, API handlers, proxy and SSE pass-through, admin endpoints. |
| `src/mock.rs` | Mock backend app, control endpoints, streaming generator. |
| `src/bin/gateway.rs` | Gateway entry point and argument parsing. |
| `src/bin/mock_backend.rs` | Mock backend entry point and flag parsing. |
| `static/` | Admin page (plain HTML, CSS, small JS), embedded into the binary. |

## 10. Logging

Request logs are one JSON object per line on stdout; startup messages go to stderr. Each line has `ts_ms`, `event`, `request_id`, `alias`, `backend`, `reason`, `status`, `ms`, `tokens`, `prompt_tokens`, `completion_tokens`, `cost_usd`. The gateway keeps the last 500 decisions in memory for the admin page.
