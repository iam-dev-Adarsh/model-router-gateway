# API examples

Copy paste commands for every endpoint. All outputs below are from one live run
of the Day 4 build on 2027-01-02, with three mocks on ports 9001 to 9003 and
the gateway on port 8080, using `config/router.toml` and these env values:

```bash
export ROUTER_API_KEYS="local-dev-key-1:dev,local-dev-key-2:batch"
export ROUTER_ADMIN_PASSWORD="change-me-admin"
```

Start the stack first (from the repo root):

```bash
docker compose up --build -d
# or locally:
./target/release/mock-backend --name mock-a --port 9001 &
./target/release/mock-backend --name mock-b --port 9002 &
./target/release/mock-backend --name mock-c --port 9003 &
./target/release/gateway --config config/router.toml &
```

Set these shell variables for the examples:

```bash
H=http://127.0.0.1:8080
K="Authorization: Bearer local-dev-key-1"
```

## GET /healthz

```bash
curl -i "$H/healthz"
```

```text
HTTP/1.1 200 OK
content-type: application/json
content-length: 48
date: Sat, 02 Jan 2027 07:49:52 GMT

{"service":"model-router-gateway","status":"ok"}
```

## GET /v1/models

```bash
curl -i -H "$K" "$H/v1/models"
```

```text
HTTP/1.1 200 OK
content-type: application/json
content-length: 111
date: Sat, 02 Jan 2027 07:49:52 GMT

{"data":[{"created":0,"id":"chat-default","object":"model","owned_by":"model-router-gateway"}],"object":"list"}
```

Missing key:

```bash
curl -i "$H/v1/models"
```

```text
HTTP/1.1 401 Unauthorized
content-type: application/json
content-length: 126
date: Sat, 02 Jan 2027 07:49:52 GMT

{"error":{"code":"invalid_api_key","message":"missing Authorization: Bearer <api key> header","type":"invalid_request_error"}}
```

## POST /v1/chat/completions, stream off

```bash
curl -i -H "$K" -H "Content-Type: application/json" -H "X-Request-Id: demo-req-1" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"say hello to me"}]}' \
  "$H/v1/chat/completions"
```

```text
HTTP/1.1 200 OK
content-type: application/json
x-request-id: demo-req-1
content-length: 303
date: Sat, 02 Jan 2027 07:49:52 GMT

{"choices":[{"finish_reason":"stop","index":0,"message":{"content":"mock-a: hello the router test stream token done","role":"assistant"}}],"created":1798876192,"id":"chatcmpl-mock-a-1","model":"chat-default","object":"chat.completion","usage":{"completion_tokens":8,"prompt_tokens":4,"total_tokens":12}}
```

## POST /v1/chat/completions, stream on

```bash
curl -i -N -H "$K" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","stream":true,"messages":[{"role":"user","content":"stream a few words"}]}' \
  "$H/v1/chat/completions"
```

```text
HTTP/1.1 200 OK
content-type: text/event-stream
cache-control: no-cache
x-request-id: req-1a2d5605f93-0001
transfer-encoding: chunked
date: Sat, 02 Jan 2027 07:49:52 GMT

data: {"choices":[{"delta":{"content":"","role":"assistant"},"finish_reason":null,"index":0}],"created":1798876192,"id":"chatcmpl-mock-b-1","model":"chat-default","object":"chat.completion.chunk"}

data: {"choices":[{"delta":{"content":"mock-b:"},"finish_reason":null,"index":0}],"created":1798876192,"id":"chatcmpl-mock-b-1","model":"chat-default","object":"chat.completion.chunk"}

... one chunk per token ...

data: {"choices":[{"delta":{"content":" done"},"finish_reason":null,"index":0}],"created":1798876469,"id":"chatcmpl-mock-b-1","model":"chat-default","object":"chat.completion.chunk"}

data: {"choices":[{"delta":{},"finish_reason":"stop","index":0}],"created":1798876469,"id":"chatcmpl-mock-b-1","model":"chat-default","object":"chat.completion.chunk"}

data: [DONE]
```

## POST /v1/chat/completions, errors

Missing `model` field:

```bash
curl -i -H "$K" -H "Content-Type: application/json" -d '{"messages":[]}' "$H/v1/chat/completions"
```

```text
HTTP/1.1 400 Bad Request
content-type: application/json
x-request-id: req-1a2d560605c-0002
content-length: 117
date: Sat, 02 Jan 2027 07:49:52 GMT

{"error":{"code":"invalid_request","message":"missing required string field `model`","type":"invalid_request_error"}}
```

Unknown alias:

```bash
curl -i -H "$K" -H "Content-Type: application/json" -d '{"model":"no-such-model","messages":[]}' "$H/v1/chat/completions"
```

```text
HTTP/1.1 404 Not Found
content-type: application/json
x-request-id: req-1a2d5606068-0003
content-length: 119
date: Sat, 02 Jan 2027 07:49:52 GMT

{"error":{"code":"model_not_found","message":"alias `no-such-model` is not configured","type":"invalid_request_error"}}
```

Rate limit (the `batch` key has 10 requests per minute; this is the 11th request):

```bash
for i in $(seq 1 10); do
  curl -s -o /dev/null -H "Authorization: Bearer local-dev-key-2" -H "Content-Type: application/json" \
    -d '{"model":"chat-default","messages":[{"role":"user","content":"hi"}]}' \
    "$H/v1/chat/completions"
done
curl -i -H "Authorization: Bearer local-dev-key-2" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"hi"}]}' \
  "$H/v1/chat/completions"
```

```text
HTTP/1.1 429 Too Many Requests
content-type: application/json
retry-after: 7
x-request-id: req-1a2d56061f7-000e
content-length: 325
date: Sat, 02 Jan 2027 07:49:53 GMT

{"error":{"code":"rate_limited","key":"batch","limit":"requests_per_minute","limit_value":10,"message":"key `batch` is over its requests_per_minute limit (10 requests per minute, used 10); resets at 1798876200000 ms (in 7 s)","reset_at_ms":1798876200000,"retry_after":7,"type":"rate_limit_error","used":10,"window":"minute"}}
```

Other chat error codes: `queue_full` and `queue_timeout` (503 with `Retry-After`), `no_backend` (503), `upstream_error` (the upstream status, for example 400), `backend_failed` (502 or 504 after all attempts fail, or `upstream_timeout`).

## GET /metrics

```bash
curl -s "$H/metrics"
```

Real lines from that run (excerpt):

```text
# TYPE router_requests_total counter
router_requests_total{route="chat-default",backend="mock-a",status="200"} 1
router_requests_total{route="chat-default",backend="mock-b",status="200"} 1
router_requests_total{route="no-such-model",backend="none",status="404"} 1
router_requests_total{route="unknown",backend="none",status="400"} 1
# TYPE router_request_duration_seconds histogram
router_request_duration_seconds_bucket{route="chat-default",le="0.25"} 2
router_request_duration_seconds_bucket{route="chat-default",le="+Inf"} 2
router_request_duration_seconds_sum{route="chat-default"} 0.193
router_request_duration_seconds_count{route="chat-default"} 2
# TYPE router_tokens_total counter
router_tokens_total{key="dev",backend="mock-a",kind="completion"} 8
router_tokens_total{key="dev",backend="mock-a",kind="prompt"} 4
# TYPE router_cost_usd_total counter
router_cost_usd_total{key="dev",backend="mock-a"} 0.0024
router_cost_usd_total{key="dev",backend="mock-b"} 0.0065
# TYPE router_breaker_state gauge
router_breaker_state{backend="mock-a"} 0
router_breaker_state{backend="mock-b"} 0
router_breaker_state{backend="mock-c"} 0
# TYPE router_queue_depth gauge
router_queue_depth{state="active"} 0
router_queue_depth{state="waiting"} 0
```

## POST /admin/api/login

Wrong password:

```bash
curl -i -H "Content-Type: application/json" -d '{"user":"admin","password":"wrong-password"}' "$H/admin/api/login"
```

```text
HTTP/1.1 401 Unauthorized
content-type: application/json
content-length: 106
date: Sat, 02 Jan 2027 07:49:52 GMT

{"error":{"code":"invalid_credentials","message":"wrong user or password","type":"invalid_request_error"}}
```

Good password, save the cookie to `cookies.txt`:

```bash
curl -i -c cookies.txt -H "Content-Type: application/json" -d '{"user":"admin","password":"change-me-admin"}' "$H/admin/api/login"
```

```text
HTTP/1.1 200 OK
content-type: application/json
set-cookie: router_admin=v1.1798904992.c072fae54902594c06741a1097a1689a4d0ebb6a51b5120160a8efc151892a22; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=28800
content-length: 32
date: Sat, 02 Jan 2027 07:49:52 GMT

{"expires_in_s":28800,"ok":true}
```

Sixth fast try from the same IP in one minute:

```text
HTTP/1.1 429 Too Many Requests
content-type: application/json
retry-after: 12
content-length: 117

{"error":{"code":"too_many_attempts","message":"too many login tries from 127.0.0.1; retry after 12 s","retry_after":12,"type":"rate_limit_error"}}
```

Without the admin password env variable, the answer is 503 with a plain text body:
`admin is disabled: environment variable `ROUTER_ADMIN_PASSWORD` is not set or is shorter than 8 characters`.

## GET /admin/api/status

Without a cookie:

```bash
curl -i "$H/admin/api/status"
```

```text
HTTP/1.1 401 Unauthorized
content-type: application/json
content-length: 97
date: Sat, 02 Jan 2027 07:49:52 GMT

{"error":{"code":"unauthorized","message":"admin login required","type":"invalid_request_error"}}
```

With the cookie from login:

```bash
curl -s -b cookies.txt "$H/admin/api/status"
```

```json
{"aliases":[{"backends":["mock-a","mock-b","mock-c"],"name":"chat-default"}],"backends":[{"breaker_opens":0,"failures":0,"health_failures":0,"health_failures_total":0,"last_check_latency_ms":1,"last_check_ms":1798876469723,"last_check_ok":true,"latency_samples":1,"max_failures":3,"name":"mock-a","open_remaining_ms":0,"probe_in_flight":false,"rolling_latency_ms":1,"state":"closed"},{"breaker_opens":0,"failures":0,"health_failures":0,"health_failures_total":0,"last_check_latency_ms":1,"last_check_ms":1798876469724,"last_check_ok":true,"latency_samples":1,"max_failures":3,"name":"mock-b","open_remaining_ms":0,"probe_in_flight":false,"rolling_latency_ms":1,"state":"closed"},{"breaker_opens":0,"failures":0,"health_failures":0,"health_failures_total":0,"last_check_latency_ms":1,"last_check_ms":1798876469723,"last_check_ok":true,"latency_samples":0,"max_failures":3,"name":"mock-c","open_remaining_ms":0,"probe_in_flight":false,"rolling_latency_ms":1,"state":"closed"}],"config_generation":1,"decisions":[{"alias":"chat-default","attempts":[{"backend":"mock-a","latency_ms":1,"outcome":"success","probe":false,"reason":"ok"}],"backend":"mock-a","candidates":[{"backend":"mock-a","weight":3},{"backend":"mock-b","weight":2}],"completion_tokens":8,"cost_usd":0.0024,"fallbacks_tried":[],"key":"dev","latency_ms":3,"partial":false,"prompt_tokens":4,"rate_limited":false,"reason":"route=chat, request_type=chat, picked mock-a by weighted round robin (weights: mock-a=3, mock-b=2)","request_id":"demo-req-1","request_type":"chat","retries":0,"skipped":[],"status":200,"total_tokens":12,"ts_ms":1798876469664,"wait_ms":0},{"alias":"unknown","attempts":[],"backend":null,"candidates":[],"completion_tokens":0,"cost_usd":0.0,"fallbacks_tried":[],"key":"dev","latency_ms":0,"partial":false,"prompt_tokens":0,"rate_limited":false,"reason":"missing required string field `model`","request_id":"req-1a2d5649a78-0002","request_type":"unknown","retries":0,"skipped":[],"status":400,"total_tokens":0,"ts_ms":1798876469880,"wait_ms":0}],"gateway":"model-router-gateway","limits":[{"day_reset_at_ms":1798934400000,"key":"batch","limits":{"daily_token_quota":20000,"requests_per_minute":10,"tokens_per_minute":5000},"minute_reset_at_ms":1798876500000,"used_daily_tokens":0,"used_requests":0,"used_tokens":0},{"day_reset_at_ms":1798934400000,"key":"dev","limits":{"daily_token_quota":1000000,"requests_per_minute":120,"tokens_per_minute":120000},"minute_reset_at_ms":1798876500000,"used_daily_tokens":25,"used_requests":3,"used_tokens":25}],"queue":{"active":0,"max_concurrent":8,"queue_size":64,"waiting":0},"routes":[{"alias":"chat-default","latency_target_ms":2000,"max_cost_per_1k_tokens":1.0,"request_type":"chat","weights":{"mock-a":3,"mock-b":2}},{"alias":"chat-default","latency_target_ms":8000,"max_cost_per_1k_tokens":1.0,"request_type":"long_context","weights":{"mock-a":1,"mock-b":3}},{"alias":"chat-default","latency_target_ms":2000,"max_cost_per_1k_tokens":0.3,"request_type":"tool_use","weights":{"mock-a":1}}],"stats":{"backends":[{"avg_latency_ms":1,"error_rate":0.0,"errors":0,"name":"mock-a","requests_per_minute":1,"traffic_share":0.5},{"avg_latency_ms":191,"error_rate":0.0,"errors":0,"name":"mock-b","requests_per_minute":1,"traffic_share":0.5},{"avg_latency_ms":0,"error_rate":0.0,"errors":0,"name":"mock-c","requests_per_minute":0,"traffic_share":0.0}],"requests_in_window":4,"window_s":60},"uptime_s":2,"usage":{"by_backend":[{"backend":"mock-a","cost_usd":0.0024,"requests":1,"tokens_in":4,"tokens_out":8},{"backend":"mock-b","cost_usd":0.0065,"requests":1,"tokens_in":5,"tokens_out":8}],"by_key":[{"cost_usd":0.0089,"key":"dev","requests":2,"tokens_in":9,"tokens_out":16}],"days":[{"cost_usd":0.0089,"day":"2027-01-02","requests":2,"tokens_in":9,"tokens_out":16}],"since_start":{"cost_usd":0.0089,"requests":2,"tokens_in":9,"tokens_out":16}}}
```

(`decisions` is shortened above to two entries; the live reply had four. The
other two were the stream request and the unknown model request.)

## POST /admin/api/logout

```bash
curl -i -b cookies.txt -c cookies.txt -X POST "$H/admin/api/logout"
```

```text
HTTP/1.1 200 OK
content-type: application/json
set-cookie: router_admin=; HttpOnly; SameSite=Lax; Path=/admin; Max-Age=0
content-length: 11
date: Sat, 02 Jan 2027 07:49:52 GMT

{"ok":true}
```

## Mock control endpoints (port 9001 is mock-a)

### GET /health

```bash
curl -i http://127.0.0.1:9001/health
```

```text
HTTP/1.1 200 OK
content-type: application/json
content-length: 31
date: Sat, 02 Jan 2027 07:49:52 GMT

{"name":"mock-a","status":"ok"}
```

While `hang` is true the answer is 503 with `{"name":"mock-a","status":"hanging"}`.

### GET /control

```bash
curl -i http://127.0.0.1:9001/control
```

```text
HTTP/1.1 200 OK
content-type: application/json
content-length: 134
date: Sat, 02 Jan 2027 07:49:52 GMT

{"name":"mock-a","latency_ms":0,"error_rate":0.0,"hang":false,"chunk_ms":20,"words_per_reply":8,"fail_after_chunks":null,"requests":1}
```

### POST /control

```bash
curl -i -H "Content-Type: application/json" -d '{"latency_ms":20}' http://127.0.0.1:9001/control
```

```text
HTTP/1.1 200 OK
content-type: application/json
content-length: 135
date: Sat, 02 Jan 2027 07:49:52 GMT

{"name":"mock-a","latency_ms":20,"error_rate":0.0,"hang":false,"chunk_ms":20,"words_per_reply":8,"fail_after_chunks":null,"requests":1}
```

Bad value:

```bash
curl -i -H "Content-Type: application/json" -d '{"error_rate":2.0}' http://127.0.0.1:9001/control
```

```text
HTTP/1.1 400 Bad Request
content-type: application/json
content-length: 127
date: Sat, 02 Jan 2027 07:49:52 GMT

{"error":{"code":"bad_control_value","message":"error_rate must be between 0.0 and 1.0, got 2","type":"invalid_request_error"}}
```

### POST /control/recover

```bash
curl -i -X POST http://127.0.0.1:9001/control/recover
```

```text
HTTP/1.1 200 OK
content-type: application/json
content-length: 135
date: Sat, 02 Jan 2027 07:49:52 GMT

{"name":"mock-a","latency_ms":20,"error_rate":0.0,"hang":false,"chunk_ms":20,"words_per_reply":8,"fail_after_chunks":null,"requests":1}
```
