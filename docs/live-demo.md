# Live demo on Modal

Public HTTPS link:

```
https://iam-dev-adarsh--model-router-gateway-gateway.us-east.modal.run
```

- Host: Modal, app `model-router-gateway`, function `gateway`, region `us-east`.
- Plan: runs on Adarsh's existing Modal account and free monthly credit. No new
  account and no paid plan.
- One container per app: three mock backends on `127.0.0.1:9001`, `9002` and
  `9003`, the gateway on `127.0.0.1:8081`, and nginx on `0.0.0.0:8080` as the
  only port Modal exposes.
- Secrets come from Modal secrets `router-admin` (`ROUTER_ADMIN_PASSWORD`) and
  `router-api-keys` (`ROUTER_API_KEYS`). No secret value is in the repo.
- Cold start: about 4.9 s for the first request after the container was idle or
  just deployed. Warm requests take about 1.0 s end to end from this machine.
- Idle: the container stops after 60 s without traffic (`scaledown_window=60`,
  `min_containers=0`), so an unused link costs nothing.

## Public surface

| Path | Reaches | Notes |
| --- | --- | --- |
| `GET /healthz` | gateway | no auth |
| `GET /metrics` | gateway | no auth, Prometheus text |
| `GET /v1/models` | gateway | needs the dev key |
| `POST /v1/chat/completions` | gateway | needs the dev key; stream on and off |
| `GET /admin` | gateway | login page |
| `POST /admin/api/login`, `POST /admin/api/logout`, `GET /admin/api/status` | gateway | login is rate limited 5 tries per minute per IP |
| `GET/POST /mock-a/control`, `POST /mock-a/control/recover`, `GET /mock-a/health` | mock-a (9001) | same for `/mock-b/...` and `/mock-c/...` |

Key limits are on for the public demo (config `deploy/modal_router.toml`):

| Key | Requests / min | Tokens / min | Daily token quota |
| --- | --- | --- | --- |
| default | 60 | 60000 | 500000 |
| dev | 60 | 60000 | 200000 |
| batch | 10 | 5000 | 20000 |

The dev key is a public demo key for reviewers and is kept in the Modal secret
`router-api-keys`. The admin password is in the Modal secret `router-admin` and
is not in the repo; ask Adarsh for it before you log in to `/admin`. No other
endpoints are exposed.

## Exact curl commands and real outputs

All outputs below are from the live link on 2027-01-02 around 09:01 UTC.

```bash
U=https://iam-dev-adarsh--model-router-gateway-gateway.us-east.modal.run
DEV_KEY=mrg-dev-live-7f3c9a21d4b8
```

### Health

```bash
curl -sS -w "\nhttp=%{http_code} time=%{time_total}s\n" "$U/healthz"
```

First request after deploy (cold start), and then a warm request:

```text
{"service":"model-router-gateway","status":"ok"}
COLD http=200 time_total=4.929918 size=48
{"service":"model-router-gateway","status":"ok"}
WARM http=200 time_total=1.021463
```

### Models

```bash
curl -sS -H "Authorization: Bearer $DEV_KEY" "$U/v1/models"
```

```text
{"data":[{"created":0,"id":"chat-default","object":"model","owned_by":"model-router-gateway"}],"object":"list"}
```

### Chat without stream

```bash
curl -sS -i -H "Authorization: Bearer $DEV_KEY" -H "Content-Type: application/json" \
  -H "X-Request-Id: live-demo-1" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"say hello from the live demo"}]}' \
  "$U/v1/chat/completions"
```

```text
HTTP/2 200
content-type: application/json
x-request-id: live-demo-1
content-length: 303

{"choices":[{"finish_reason":"stop","index":0,"message":{"content":"mock-a: hello the router test stream token done","role":"assistant"}}],"created":1798880481,"id":"chatcmpl-mock-a-1","model":"chat-default","object":"chat.completion","usage":{"completion_tokens":8,"prompt_tokens":8,"total_tokens":16}}
```

### Chat with stream

```bash
curl -sS -N -H "Authorization: Bearer $DEV_KEY" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","stream":true,"messages":[{"role":"user","content":"stream a few words"}]}' \
  "$U/v1/chat/completions"
```

```text
HTTP/2 200
content-type: text/event-stream
cache-control: no-cache
x-request-id: req-1a2d5a1d36b-0001

data: {"choices":[{"delta":{"content":"","role":"assistant"},"finish_reason":null,"index":0}],...}
data: {"choices":[{"delta":{"content":"mock-b:"},"finish_reason":null,"index":0}],...}
... one chunk per token ...
data: {"choices":[{"delta":{},"finish_reason":"stop","index":0}],"created":1798880482,"id":"chatcmpl-mock-b-1","model":"chat-default","object":"chat.completion.chunk"}

data: [DONE]
```

### Metrics

```bash
curl -sS "$U/metrics" | grep -E '^router_(requests_total|breaker_state|queue_depth|tokens_total|cost_usd_total)'
```

```text
router_requests_total{route="chat-default",backend="mock-a",status="200"} 1
router_requests_total{route="chat-default",backend="mock-b",status="200"} 1
router_tokens_total{key="dev",backend="mock-a",kind="completion"} 8
router_tokens_total{key="dev",backend="mock-a",kind="prompt"} 8
router_tokens_total{key="dev",backend="mock-b",kind="completion"} 8
router_tokens_total{key="dev",backend="mock-b",kind="prompt"} 5
router_cost_usd_total{key="dev",backend="mock-a"} 0.0032
router_cost_usd_total{key="dev",backend="mock-b"} 0.0065
router_breaker_state{backend="mock-a"} 0
router_breaker_state{backend="mock-b"} 0
router_breaker_state{backend="mock-c"} 0
router_queue_depth{state="active"} 0
router_queue_depth{state="waiting"} 0
```

`GET /metrics` and `GET /admin` returned HTTP 200 (`/admin` content type
`text/html; charset=utf-8`).

### Admin

Status without a cookie:

```bash
curl -sS -i "$U/admin/api/status"
```

```text
HTTP/2 401
{"error":{"code":"unauthorized","message":"admin login required","type":"invalid_request_error"}}
```

Login (ask Adarsh for the password; it is in the Modal secret `router-admin`):

```bash
curl -sS -i -c cookies.txt -H "Content-Type: application/json" \
  -d '{"user":"admin","password":"<admin password>"}' "$U/admin/api/login"
```

```text
HTTP/2 200
content-type: application/json
set-cookie: router_admin=v1.1798909285.<signature>; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=28800

{"expires_in_s":28800,"ok":true}
```

Status with the cookie:

```bash
curl -sS -b cookies.txt "$U/admin/api/status"
```

Returns HTTP 200 with keys `aliases`, `backends`, `config_generation`,
`decisions`, `gateway`, `limits`, `queue`, `routes`, `stats`, `uptime_s` and
`usage`; `config_generation` was 1 and all three backends were `closed`.

Logout:

```bash
curl -sS -i -b cookies.txt -X POST "$U/admin/api/logout"
```

```text
HTTP/2 200
set-cookie: router_admin=; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=0
{"ok":true}
```

### Mock control

```bash
curl -sS "$U/mock-a/control"
```

```text
{"name":"mock-a","latency_ms":20,"error_rate":0.0,"hang":false,"chunk_ms":20,"words_per_reply":8,"fail_after_chunks":null,"requests":1}
```

Break a mock on the live link, then heal it:

```bash
curl -sS -X POST -H "Content-Type: application/json" -d '{"error_rate":1.0}' "$U/mock-a/control"
curl -sS -X POST "$U/mock-a/control/recover"
```

`GET /mock-c/health` returned `{"name":"mock-c","status":"ok"}`.

## Deploy again

```bash
modal secret create router-admin ROUTER_ADMIN_PASSWORD=<value>          # once
modal secret create router-api-keys ROUTER_API_KEYS="<key>:dev,<key>:batch"  # once
modal deploy deploy/modal_app.py
```

Use the Modal CLI from the repo root. The file `deploy/modal_app.py` builds
`gateway` and `mock-backend` inside the image from `src/`, `Cargo.toml`,
`Cargo.lock` and `static/`.
