# Changelog

## 1.0.0

First complete version, built in four days.

### Routing and resilience

- One gateway in front of three backends. Clients call `POST /v1/chat/completions`
  with a model alias; the gateway picks a backend by request type, cost ceiling,
  latency target and weights.
- Three request types: chat, long context and tool use.
- Retries with backoff and fallback along the candidate list, so a failed
  backend attempt moves to the next one without the client seeing it.
- Circuit breaker per backend: opens after repeated failures, skips the backend
  while open, sends one half-open probe, closes on success.
- Active health checks that mark an unhealthy backend and count failures.
- Streaming replies pass through as server-sent events. A broken stream is
  logged as partial and does not retry after bytes were sent.
- Bounded request queue with priority per key, a wait timeout and 503 answers
  with `Retry-After` when full.
- Request id on every chat reply: taken from `X-Request-Id` when safe, made by
  the gateway otherwise, always echoed back.

### Limits, cost and admin

- Per key limits: requests per minute, tokens per minute and a daily token
  quota, with clear 429 bodies that name the key, the limit and the reset time.
- Token count and cost per key, backend and UTC day, from per backend prices.
- Admin page `GET /admin` with plain tables and bars: queue, backend state,
  last minute traffic, cost and tokens, limits, recent requests and routes.
- Admin API with cookie login, logout and a status snapshot.

### Operations

- Prometheus metrics on `/metrics` at port 8080 and a JSON health check on
  `/healthz`.
- One JSON log line per chat request, with key, route, backend, attempts,
  retries, fallbacks, status, tokens, cost, latency, reason and request id.
- Config hot reload on SIGHUP that validates first, keeps the old config on a
  bad file and lets in-flight requests keep their snapshot.
- Secrets from environment variables only. Admin endpoints answer 503 with the
  reason when the admin password is missing.
- Admin session as a signed HttpOnly cookie with expiry, 5 login tries per
  minute per IP, and logout that clears the cookie.
- `gateway config check --config <path>` prints each backend, route and limit,
  and exits non zero with field errors when the file is invalid.
- Docker Compose file with the gateway and three mocks, healthchecks and env
  values from the shell or a gitignored `.env`. `.env.example` lists the names.
- Install script for Ubuntu, load run script with a saved report, OpenAPI spec,
  curl examples, Prometheus alert rules, Grafana dashboard and design notes.

### Mock backend

- `mock-backend` binary with the same chat-completions shape, streaming,
  tunable latency, error rate, hang, chunk delay and mid-stream failure, plus
  `/control` and `/control/recover` endpoints to change these at runtime.
