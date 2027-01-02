# Demo video script (5 to 8 minutes)

For Adarsh. Record the screen at 1440 wide or more. Use a terminal with a large
font. Do the steps in order. Start the stack before you press record, then show
the setup in the first step.

Prepare the stack in one terminal (terminal A) before recording:

```bash
cd /mnt/d/ai-systems-portfolio/model-router-gateway
./scripts/load_run.sh >/dev/null 2>&1 || true   # not needed on camera; skip this line
```

Do not run the load script on camera. Start the four processes by hand so the
viewer sees them:

```bash
export ROUTER_API_KEYS="local-dev-key-1:dev,local-dev-key-2:batch"
export ROUTER_ADMIN_PASSWORD="change-me-admin"

./target/release/mock-backend --name mock-a --port 9001 &
./target/release/mock-backend --name mock-b --port 9002 &
./target/release/mock-backend --name mock-c --port 9003 &
./target/release/gateway --config config/router.toml &
```

Use a second terminal (terminal B) for the curls. Put this at the top of
terminal B:

```bash
H=http://127.0.0.1:8080
K="Authorization: Bearer local-dev-key-1"
```

Keep the total under 8 minutes. The time boxes below add up to about 7:15.

## 0:00 to 0:40. Opening

Say: this is model-router-gateway, one endpoint in front of three model
backends. It routes by request type, retries and falls back, opens a breaker
on a bad backend, limits keys, and logs every request as one JSON line.
Terminal A is already showing the three mocks and the gateway start line
`gateway listening on http://127.0.0.1:8080`.

## 0:40 to 1:00. Health

```bash
curl -s "$H/healthz"
```

Viewer sees: `{"service":"model-router-gateway","status":"ok"}`.

## 1:00 to 1:15. Models

```bash
curl -s -H "$K" "$H/v1/models"
```

Viewer sees: a list with one model, `chat-default`. Say: model ids are aliases
from `config/router.toml`; the alias maps request types to backends.

## 1:15 to 1:50. Chat without stream

```bash
curl -s -H "$K" -H "Content-Type: application/json" -H "X-Request-Id: demo-1" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"say hello"}]}' \
  "$H/v1/chat/completions"
```

Viewer sees: one JSON chat completion with a mock reply. Say: the reply came
through the gateway from one mock, and the request id `demo-1` goes into the
log line and comes back in the `X-Request-Id` response header. Show the header:

```bash
curl -s -i -H "$K" -H "Content-Type: application/json" -H "X-Request-Id: demo-1" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"say hello"}]}' \
  "$H/v1/chat/completions" | head -8
```

## 1:50 to 2:30. Chat with stream

```bash
curl -s -N -H "$K" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","stream":true,"messages":[{"role":"user","content":"stream a few words"}]}' \
  "$H/v1/chat/completions"
```

Viewer sees: `data:` lines with one chunk per token, then a finish chunk, then
`data: [DONE]`. Say: the gateway passes server-sent events through and counts
tokens as the stream passes. It does not retry after bytes are sent, because
the client has already seen part of the reply.

## 2:30 to 3:05. Rate limit 429

The `batch` key has a limit of 10 requests per minute and a daily token quota
of 20000 tokens. Use the `batch` key for 11 requests:

```bash
for i in $(seq 1 10); do
  curl -s -o /dev/null -H "Authorization: Bearer local-dev-key-2" -H "Content-Type: application/json" \
    -d '{"model":"chat-default","messages":[{"role":"user","content":"hi"}]}' \
    "$H/v1/chat/completions"
done
curl -s -i -H "Authorization: Bearer local-dev-key-2" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"hi"}]}' \
  "$H/v1/chat/completions"
```

Viewer sees: the first 10 requests return silently; the 11th prints `HTTP/1.1
429 Too Many Requests`, a `retry-after` header, and a JSON error body with
`code: rate_limited`, `key: batch`, `limit: requests_per_minute`,
`limit_value: 10`, `used: 10`, `reset_at_ms` and `retry_after`. Say: the body
tells the client which key, which limit and when it resets.

If the run is too close to a minute boundary and the 11th request slips into
the next minute, run the loop again right away.

## 3:05 to 4:20. Breaker opening with one mock down

Take mock-a down first, on camera:

```bash
curl -s -X POST -H "Content-Type: application/json" -d '{"error_rate":1.0}' \
  http://127.0.0.1:9001/control
```

Viewer sees: JSON with `"name":"mock-a"` and `"error_rate":1.0`.

Send requests until the breaker opens. mock-a is picked first for chat by
weight 3 of 5. Three failed attempts open its breaker. Use the `dev` key:

```bash
for i in $(seq 1 12); do
  curl -s -o /dev/null -w "%{http_code} " -H "$K" -H "Content-Type: application/json" \
    -d '{"model":"chat-default","messages":[{"role":"user","content":"breaker demo"}]}' \
    "$H/v1/chat/completions"
done
echo
```

Viewer sees: every reply is `200` even though mock-a fails every time. Say:
the failed attempt on mock-a is retried on mock-b or mock-c in the same
request. Watch the gateway log in terminal A for breaker change lines, or
show them from the log:

```bash
grep '"event":"breaker_change"' gateway.log | tail -3
```

If the gateway was started in terminal A without a log file, show the lines
from a fresh gateway start in the next step instead. Say: `closed -> open` is
written when the third failure in a row opens the breaker, with the backend
name, the reason and the open count.

## 4:20 to 4:50. Fallback to another mock

Send one more request and show the full JSON body and the decision line from
the log:

```bash
curl -s -H "$K" -H "Content-Type: application/json" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"fallback demo"}]}' \
  "$H/v1/chat/completions"
```

Viewer sees: a normal reply with content starting with `mock-b:` or `mock-c:`.
Say: the plan started with mock-a, which is open, so the gateway skipped it and
sent the request to another mock. When mock-a answers errors again after the
open window, one half-open probe is sent; if the probe fails, the breaker
opens again.

Show the open state with one line:

```bash
curl -s "$H/metrics" | grep '^router_breaker_state'
```

Viewer sees: `router_breaker_state{backend="mock-a"} 2` (open) and `0`
(closed) for the other two mocks.

Now heal mock-a so the rest of the demo is calm:

```bash
curl -s -X POST http://127.0.0.1:9001/control/recover >/dev/null
```

## 4:50 to 5:20. Config check command

```bash
./target/release/gateway config check --config config/router.toml
```

Viewer sees: `config OK: config/router.toml`, then the three backends with
URL, weight, cost, max failures and open time, the three routes for chat,
long context and tool use, and the limits for the default key, `dev` and
`batch`. Say: the same checks run at start and on SIGHUP reload. Show one
broken field quickly with a temporary copy:

```bash
sed 's/port = 8080/port = 0/' config/router.toml > /tmp/broken.toml
./target/release/gateway config check --config /tmp/broken.toml; echo "exit=$?"
```

Viewer sees: `config error: ... server.port ... 1 and 65535` and `exit=2`.

## 5:20 to 6:20. Dashboard

Open a browser at `http://127.0.0.1:8080/admin`. Log in with user `admin` and
password `change-me-admin`.

Viewer sees: the page header with generation and uptime, then:

- Queue depth bars: running now and waiting.
- Backends table: state, latency, requests per minute, error rate, traffic
  split, health, failures, breaker opens.
- Last minute traffic bars.
- Cost and tokens per key, per backend and per UTC day.
- Key limits with used counts and reset times.
- Last 20 requests with status, latency, retries, tokens, cost and the routing
  reason on one line.
- Routes table.

Point at the mock-a row: breaker opens is 1 or more from the demo. Point at the
last 20 requests table: the retry shows on the requests that fell back. Then
press Log out and show the login form comes back.

## 6:20 to 6:50. Metrics scrape

```bash
curl -s "$H/metrics" | grep -E '^router_(requests_total|request_duration_seconds_count|breaker_state|queue_depth|tokens_total|cost_usd_total)' | head -25
```

Viewer sees: Prometheus text lines with real values: request counts by route,
backend and status, duration histogram counts, breaker state per backend,
queue depth active and waiting, tokens and cost by key. Say: the alert rules
in `ops/alerts.yml` and the Grafana dashboard in `ops/grafana-dashboard.json`
use only these metric names.

## 6:50 to 7:15. Closing

Show the repo files briefly (`ls docs ops scripts`) and say: the OpenAPI spec
and curl examples are in `docs/`, alert rules and the dashboard in `ops/`,
the load run and this soak run in `docs/`, and the design notes in `docs/design.md`.
Stop the stack in terminal A with Ctrl+C.
