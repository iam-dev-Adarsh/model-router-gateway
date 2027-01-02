#!/usr/bin/env bash
# Soak and failure run: 16 requests per second for 10 minutes (about 9600
# requests) against the gateway with three mock backends, where mock-a returns
# errors (error_rate 1.0). Samples queue depth and gateway memory once a second.
# Prints the report and writes it to docs/soak-run.md.
# Usage: scripts/soak_run.sh
# Override with DURATION_S, RATE_RPS or LATENCY_MS environment variables.

set -u

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DURATION_S="${DURATION_S:-600}"
RATE_RPS="${RATE_RPS:-16}"
TOTAL=$((DURATION_S * RATE_RPS))
LATENCY_MS="${LATENCY_MS:-20}"
GATEWAY_URL="http://127.0.0.1:8080"
API_KEY="local-dev-key-1"
ADMIN_PASSWORD="change-me-admin"
TMP_DIR="$(mktemp -d)"
PIDS=()
REPORT="$ROOT/docs/soak-run.md"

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

# Config copy with high key limits so the run is not rate limited.
sed -e 's/^requests_per_minute = 120$/requests_per_minute = 1000000/' \
    -e 's/^tokens_per_minute = 120000$/tokens_per_minute = 1000000000/' \
    -e 's/^daily_token_quota = 1000000$/daily_token_quota = 1000000000000/' \
    "$ROOT/config/router.toml" >"$TMP_DIR/router.toml"

mkdir -p "$TMP_DIR/results"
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
GW_PID=$!
PIDS+=($GW_PID)
wait_url "$GATEWAY_URL/healthz"
sleep 2.2

echo "Mock backends up. Setting mock-a error_rate to 1.0."
curl -sS -m 5 -X POST -H "Content-Type: application/json" \
  -d '{"error_rate":1.0}' http://127.0.0.1:9001/control >/dev/null || fail "mock-a control failed"

run_one() {
  curl -sS -m 15 -o /dev/null -w '%{http_code} %{time_total}\n' \
    -H "Authorization: Bearer ${API_KEY}" \
    -H "Content-Type: application/json" \
    -d "{\"model\":\"chat-default\",\"messages\":[{\"role\":\"user\",\"content\":\"soak request $1\"}]}" \
    "${GATEWAY_URL}/v1/chat/completions" 2>/dev/null || echo "000 0"
}
export -f run_one
export API_KEY GATEWAY_URL

# Sample queue depth and gateway RSS once a second in the background.
(
  while [ ! -f "$TMP_DIR/stop" ]; do
    metrics=$(curl -sS -m 2 "$GATEWAY_URL/metrics" 2>/dev/null || true)
    active=$(printf '%s\n' "$metrics" | sed -n 's/^router_queue_depth{state="active"} //p' | head -1)
    waiting=$(printf '%s\n' "$metrics" | sed -n 's/^router_queue_depth{state="waiting"} //p' | head -1)
    rss=$(ps -o rss= -p "$GW_PID" 2>/dev/null | tr -d ' ')
    echo "${waiting:-0} ${active:-0} ${rss:-0}" >>"$TMP_DIR/samples"
    sleep 1
  done
) &
SAMPLER_PID=$!

echo "Sending $TOTAL requests at $RATE_RPS requests/s for $DURATION_S s..."
START_NS=$(date +%s%N)
JOBS=()
for i in $(seq 1 "$TOTAL"); do
  target_ns=$((START_NS + i * 1000000000 / RATE_RPS))
  now_ns=$(date +%s%N)
  if [ "$target_ns" -gt "$now_ns" ]; then
    wait_s=$(awk -v d="$((target_ns - now_ns))" 'BEGIN { printf "%.3f", d / 1000000000 }')
    sleep "$wait_s"
  fi
  run_one "$i" >"$TMP_DIR/results/$i" &
  JOBS+=($!)
done
for pid in "${JOBS[@]}"; do
  wait "$pid" 2>/dev/null || true
done
END_NS=$(date +%s%N)
touch "$TMP_DIR/stop"
wait "$SAMPLER_PID" 2>/dev/null || true
RSS_END_KB=$(ps -o rss= -p "$GW_PID" 2>/dev/null | tr -d ' ')
WALL_S=$(awk -v a="$START_NS" -v b="$END_NS" 'BEGIN { printf "%.3f", (b - a) / 1000000000 }')

cat "$TMP_DIR"/results/* >"$TMP_DIR/results.txt"
SUCCESS=$(awk '$1 == 200 { n++ } END { print n + 0 }' "$TMP_DIR/results.txt")
TOTAL_DONE=$(wc -l <"$TMP_DIR/results.txt" | tr -d ' ')
FAILED=$((TOTAL_DONE - SUCCESS))
SUCCESS_RATE=$(awk -v s="$SUCCESS" -v t="$TOTAL_DONE" 'BEGIN { if (t > 0) printf "%.2f", 100 * s / t; else printf "0.00" }')
THROUGHPUT=$(awk -v t="$TOTAL_DONE" -v w="$WALL_S" 'BEGIN { if (w > 0) printf "%.2f", t / w; else printf "0.00" }')
awk '$1 == 200 { print $2 }' "$TMP_DIR/results.txt" | sort -n >"$TMP_DIR/ok_times"
awk '$1 != 200 { print $1 }' "$TMP_DIR/results.txt" | sort | uniq -c >"$TMP_DIR/bad_status"

percentile() {
  awk -v p="$1" '{ a[n++] = $1 } END {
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
RETRIES_TOTAL=$(grep -o '"retries":[0-9]*' "$TMP_DIR/gateway.log" | cut -d: -f2 | awk '{ s += $1 } END { print s + 0 }')
REQUESTS_WITH_RETRY=$(grep -c '"retries":[1-9]' "$TMP_DIR/gateway.log" || true)
FALLBACK_REQUESTS=$(grep -c '"fallbacks_tried":\["' "$TMP_DIR/gateway.log" || true)
BREAKER_SKIPS=$(grep -o '"reason":"breaker open"' "$TMP_DIR/gateway.log" | wc -l | tr -d ' ')
BAD_STATUS_TEXT=$(awk '{ printf "%s x%s, ", $2, $1 }' "$TMP_DIR/bad_status")

grep '"event":"breaker_change"' "$TMP_DIR/gateway.log" >"$TMP_DIR/breaker.log" || true
BREAKER_EVENTS=$(wc -l <"$TMP_DIR/breaker.log" | tr -d ' ')
BREAKER_OPENS=$(grep -c '"to":"open"' "$TMP_DIR/breaker.log" || true)
BREAKER_CLOSES=$(grep -c '"to":"closed"' "$TMP_DIR/breaker.log" || true)
BREAKER_HALF=$(grep -c '"to":"half-open"' "$TMP_DIR/breaker.log" || true)
# First and last event times relative to the first request.
BREAKER_FIRST=$(awk -v start="$START_NS" '
  match($0, /"ts_ms":[0-9]+/) {
    ts = substr($0, RSTART + 8, RLENGTH - 8) + 0
    match($0, /"backend":"[^"]+"/); b = substr($0, RSTART + 11, RLENGTH - 12)
    match($0, /"from":"[^"]+"/); f = substr($0, RSTART + 8, RLENGTH - 9)
    match($0, /"to":"[^"]+"/); t = substr($0, RSTART + 6, RLENGTH - 7)
    rel = (ts * 1000000 - start) / 1000000000
    if (rel < 0) rel = 0
    printf "t=+%.2fs %s %s -> %s; ", rel, b, f, t
  }' "$TMP_DIR/breaker.log")
BREAKER_LAST=$(awk -v start="$START_NS" '
  match($0, /"ts_ms":[0-9]+/) {
    ts = substr($0, RSTART + 8, RLENGTH - 8) + 0
    match($0, /"backend":"[^"]+"/); b = substr($0, RSTART + 11, RLENGTH - 12)
    match($0, /"from":"[^"]+"/); f = substr($0, RSTART + 8, RLENGTH - 9)
    match($0, /"to":"[^"]+"/); t = substr($0, RSTART + 6, RLENGTH - 7)
    rel = (ts * 1000000 - start) / 1000000000
    if (rel < 0) rel = 0
    line = sprintf("t=+%.2fs %s %s -> %s", rel, b, f, t)
  }
  END { print line }' "$TMP_DIR/breaker.log")

WAIT_HIGH=$(awk 'BEGIN { m = 0 } { if ($1 + 0 > m) m = $1 + 0 } END { print m }' "$TMP_DIR/samples" 2>/dev/null || echo 0)
ACTIVE_HIGH=$(awk 'BEGIN { m = 0 } { if ($2 + 0 > m) m = $2 + 0 } END { print m }' "$TMP_DIR/samples" 2>/dev/null || echo 0)
RSS_PEAK_KB=$(awk 'BEGIN { m = 0 } { if ($3 + 0 > m) m = $3 + 0 } END { print m }' "$TMP_DIR/samples" 2>/dev/null || echo 0)
SAMPLES=$(wc -l <"$TMP_DIR/samples" 2>/dev/null | tr -d ' ' || echo 0)
RSS_END_KB=${RSS_END_KB:-0}
RSS_END_MB=$(awk -v k="$RSS_END_KB" 'BEGIN { printf "%.1f", k / 1024 }')
RSS_PEAK_MB=$(awk -v k="$RSS_PEAK_KB" 'BEGIN { printf "%.1f", k / 1024 }')

{
  echo "# Soak and failure run"
  echo
  echo "Run date: $(date -u '+%Y-%m-%d %H:%M:%S UTC')"
  echo
  echo "Setup:"
  echo
  echo "- Gateway from \`${BIN_DIR#$ROOT/}/gateway\` with \`config/router.toml\` (dev key limit raised in a temp copy so the run is not rate limited)."
  echo "- Three mock backends on ports 9001, 9002 and 9003, latency ${LATENCY_MS} ms per reply."
  echo "- Mock-a set to \`error_rate 1.0\` through \`POST http://127.0.0.1:9001/control\` before the run starts."
  echo "- \`scripts/soak_run.sh\`: $TOTAL requests paced at $RATE_RPS requests/s for $DURATION_S s, non-stream chat completions on alias \`chat-default\`."
  echo "- Queue depth and gateway RSS sampled once a second ($SAMPLES samples)."
  echo
  echo "| Metric | Value |"
  echo "| --- | --- |"
  echo "| Requests sent | $TOTAL |"
  echo "| Requests finished | $TOTAL_DONE |"
  echo "| Success count (HTTP 200) | $SUCCESS |"
  echo "| Error count | $FAILED |"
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
  echo "| Breaker change log lines | $BREAKER_EVENTS |"
  echo "| Breaker open events | $BREAKER_OPENS |"
  echo "| Breaker close events | $BREAKER_CLOSES |"
  echo "| Breaker half-open probes | $BREAKER_HALF |"
  echo "| Queue high water mark (waiting) | $WAIT_HIGH |"
  echo "| Queue high water mark (active) | $ACTIVE_HIGH |"
  echo "| Gateway RSS at end | ${RSS_END_MB} MB (${RSS_END_KB} kB from ps) |"
  echo "| Gateway RSS peak sample | ${RSS_PEAK_MB} MB |"
  echo "| Request log lines | $REQUEST_LINES |"
  echo
  echo "Failed status counts: ${BAD_STATUS_TEXT:-none}"
  echo
  echo "Breaker open and close times:"
  echo
  echo "- First events: ${BREAKER_FIRST:-none}"
  echo "- Last event: ${BREAKER_LAST:-none}"
  echo
  echo "Notes:"
  echo
  echo "- Latency is client side \`curl time_total\` for successful requests, in milliseconds."
  echo "- Percentiles use nearest rank over the successful request latencies."
  echo "- mock-a fails every request, so the breaker opens, skips mock-a while open, probes it half-open and opens again when the probe fails. Requests fall back to mock-b or mock-c on the same request."
  echo "- Queue samples come from \`router_queue_depth\` on \`/metrics\`. RSS comes from \`ps -o rss\` on the gateway process."
  echo "- Success rate target is 99 percent or better. This run: ${SUCCESS_RATE} percent."
} >"$REPORT"

cat "$REPORT"

if [ "$SUCCESS" -eq "$TOTAL_DONE" ] && [ "$TOTAL_DONE" -eq "$TOTAL" ]; then
  echo "PASS: $SUCCESS of $TOTAL_DONE requests succeeded, ${SUCCESS_RATE}%, ${THROUGHPUT} requests/s, RSS ${RSS_END_MB} MB"
  exit 0
fi
echo "FAIL: $SUCCESS of $TOTAL_DONE requests succeeded"
exit 1
