#!/usr/bin/env bash
# Reliability run: 300 chat requests at concurrency 16 against the gateway with
# three mock backends, where mock-a returns errors (error_rate 1.0).
# Prints the report and writes it to docs/load-run.md.
# Usage: scripts/load_run.sh
# Override with REQUESTS, CONCURRENCY or LATENCY_MS environment variables.

set -u

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REQUESTS="${REQUESTS:-300}"
CONCURRENCY="${CONCURRENCY:-16}"
LATENCY_MS="${LATENCY_MS:-20}"
GATEWAY_URL="http://127.0.0.1:8080"
API_KEY="local-dev-key-1"
ADMIN_PASSWORD="change-me-admin"
TMP_DIR="$(mktemp -d)"
PIDS=()
REPORT="$ROOT/docs/load-run.md"

if [ -x "$ROOT/target/release/gateway" ] && [ -x "$ROOT/target/release/mock-backend" ]; then
  BIN_DIR="$ROOT/target/release"
elif [ -x "$ROOT/target/debug/gateway" ] && [ -x "$ROOT/target/debug/mock-backend" ]; then
  BIN_DIR="$ROOT/target/debug"
else
  echo "FAIL: build first with: cargo build --release"
  exit 1
fi

cleanup() {
  for pid in "${PIDS[@]}"; do
    kill "$pid" 2>/dev/null || true
  done
  wait 2>/dev/null || true
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $1"
  exit 1
}

wait_url() {
  local url="$1"
  local i
  for i in $(seq 1 100); do
    if curl -fsS -m 2 "$url" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  fail "timed out waiting for $url"
}

# Config copy with high key limits so the 300 requests are not rate limited.
sed -e 's/^requests_per_minute = 120$/requests_per_minute = 1000000/' \
    -e 's/^tokens_per_minute = 120000$/tokens_per_minute = 1000000000/' \
    -e 's/^daily_token_quota = 1000000$/daily_token_quota = 1000000000000/' \
    "$ROOT/config/router.toml" >"$TMP_DIR/router.toml"

"$BIN_DIR/mock-backend" --name mock-a --port 9001 --latency-ms "$LATENCY_MS" >"$TMP_DIR/mock-a.log" 2>&1 &
PIDS+=($!)
"$BIN_DIR/mock-backend" --name mock-b --port 9002 --latency-ms "$LATENCY_MS" >"$TMP_DIR/mock-b.log" 2>&1 &
PIDS+=($!)
"$BIN_DIR/mock-backend" --name mock-c --port 9003 --latency-ms "$LATENCY_MS" >"$TMP_DIR/mock-c.log" 2>&1 &
PIDS+=($!)
wait_url "http://127.0.0.1:9001/health"
wait_url "http://127.0.0.1:9002/health"
wait_url "http://127.0.0.1:9003/health"

ROUTER_API_KEYS="${API_KEY}:dev,local-dev-key-2:batch" \
ROUTER_ADMIN_PASSWORD="${ADMIN_PASSWORD}" \
  "$BIN_DIR/gateway" --config "$TMP_DIR/router.toml" >"$TMP_DIR/gateway.log" 2>&1 &
PIDS+=($!)
wait_url "$GATEWAY_URL/healthz"
sleep 2.2

echo "Mock backends up. Setting mock-a error_rate to 1.0."
curl -sS -m 5 -X POST -H "Content-Type: application/json" \
  -d '{"error_rate":1.0}' http://127.0.0.1:9001/control >/dev/null || fail "mock-a control failed"

run_one() {
  curl -sS -m 15 -o /dev/null -w '%{http_code} %{time_total}\n' \
    -H "Authorization: Bearer ${API_KEY}" \
    -H "Content-Type: application/json" \
    -d "{\"model\":\"chat-default\",\"messages\":[{\"role\":\"user\",\"content\":\"load test request $1\"}]}" \
    "${GATEWAY_URL}/v1/chat/completions" 2>/dev/null || echo "000 0"
}
export -f run_one
export API_KEY GATEWAY_URL

echo "Sending $REQUESTS requests, concurrency $CONCURRENCY..."
START_NS=$(date +%s%N)
seq 1 "$REQUESTS" | xargs -P "$CONCURRENCY" -I{} bash -c 'run_one {}' >"$TMP_DIR/results"
END_NS=$(date +%s%N)
WALL_S=$(awk -v a="$START_NS" -v b="$END_NS" 'BEGIN{printf "%.3f", (b-a)/1000000000}')

SUCCESS=$(awk '$1 == 200 {n++} END {print n+0}' "$TMP_DIR/results")
TOTAL=$(wc -l <"$TMP_DIR/results" | tr -d ' ')
FAILED=$((TOTAL - SUCCESS))
SUCCESS_RATE=$(awk -v s="$SUCCESS" -v t="$TOTAL" 'BEGIN{ if (t>0) printf "%.2f", 100*s/t; else printf "0.00" }')
THROUGHPUT=$(awk -v t="$TOTAL" -v w="$WALL_S" 'BEGIN{ if (w>0) printf "%.1f", t/w; else printf "0.0" }')
awk '$1 == 200 {print $2}' "$TMP_DIR/results" | sort -n >"$TMP_DIR/ok_times"
awk '$1 != 200 {print $1}' "$TMP_DIR/results" | sort | uniq -c >"$TMP_DIR/bad_status"

percentile() {
  awk -v p="$1" '{a[n++]=$1} END {
    if (n == 0) { print "0.0"; exit }
    idx = int((p * n + 99) / 100) - 1
    if (idx < 0) idx = 0
    if (idx >= n) idx = n - 1
    printf "%.1f", a[idx] * 1000
  }' "$TMP_DIR/ok_times"
}
P50=$(percentile 50)
P95=$(percentile 95)
P99=$(percentile 99)

REQUEST_LINES=$(grep -c '"event":"request"' "$TMP_DIR/gateway.log" || true)
RETRIES_TOTAL=$(grep -o '"retries":[0-9]*' "$TMP_DIR/gateway.log" | cut -d: -f2 | awk '{s+=$1} END{print s+0}')
REQUESTS_WITH_RETRY=$(grep -c '"retries":[1-9]' "$TMP_DIR/gateway.log" || true)
FALLBACK_REQUESTS=$(grep -c '"fallbacks_tried":\["' "$TMP_DIR/gateway.log" || true)
BREAKER_SKIPS=$(grep -o '"reason":"breaker open"' "$TMP_DIR/gateway.log" | wc -l | tr -d ' ')
BREAKER_OPENS=$(grep -c '"event":"breaker_change"' "$TMP_DIR/gateway.log" || true)
BAD_STATUS_TEXT=$(awk '{printf "%s x%s, ", $2, $1}' "$TMP_DIR/bad_status")

{
  echo "# Load run"
  echo
  echo "Run date: $(date -u '+%Y-%m-%d %H:%M:%S UTC')"
  echo
  echo "Setup:"
  echo
  echo "- Gateway from \`target/release/gateway\` with \`config/router.toml\` (dev key limit raised in a temp copy so the run is not rate limited)."
  echo "- Three mock backends on ports 9001, 9002 and 9003, latency ${LATENCY_MS} ms per reply."
  echo "- Mock-a set to \`error_rate 1.0\` through \`POST http://127.0.0.1:9001/control\` before the run starts."
  echo "- \`scripts/load_run.sh\`: $REQUESTS requests, concurrency $CONCURRENCY, non-stream chat completions on alias \`chat-default\`."
  echo
  echo "| Metric | Value |"
  echo "| --- | --- |"
  echo "| Requests sent | $TOTAL |"
  echo "| Success count (HTTP 200) | $SUCCESS |"
  echo "| Failed count | $FAILED |"
  echo "| Success rate | ${SUCCESS_RATE}% |"
  echo "| Throughput | ${THROUGHPUT} requests/s |"
  echo "| Wall time | ${WALL_S} s |"
  echo "| Latency p50 | ${P50} ms |"
  echo "| Latency p95 | ${P95} ms |"
  echo "| Latency p99 | ${P99} ms |"
  echo "| Retries (sum of retries over requests) | $RETRIES_TOTAL |"
  echo "| Requests with at least one retry | $REQUESTS_WITH_RETRY |"
  echo "| Requests with fallbacks_tried | $FALLBACK_REQUESTS |"
  echo "| Backends skipped with breaker open | $BREAKER_SKIPS |"
  echo "| Breaker change log lines | $BREAKER_OPENS |"
  echo "| Request log lines | $REQUEST_LINES |"
  echo
  echo "Failed status counts: ${BAD_STATUS_TEXT:-none}"
  echo
  echo "Notes:"
  echo
  echo "- Latency is client side \`curl time_total\` for successful requests, in milliseconds."
  echo "- Percentiles use nearest rank over the successful request latencies."
  echo "- A retry is one failed attempt before the final attempt. mock-a fails first, then the request falls back to mock-b or mock-c on the same request."
  echo "- Success rate target is 99 percent or better. This run: ${SUCCESS_RATE} percent."
} >"$REPORT"

cat "$REPORT"

if [ "$SUCCESS" -eq "$TOTAL" ] && [ "$TOTAL" -eq "$REQUESTS" ]; then
  echo "PASS: $SUCCESS of $TOTAL requests succeeded, ${SUCCESS_RATE}%, ${THROUGHPUT} requests/s"
  exit 0
fi
echo "FAIL: $SUCCESS of $TOTAL requests succeeded"
exit 1
