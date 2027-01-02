#!/usr/bin/env bash
# Chaos 3: fill the request queue and show a 503 queue_full reply, then drain.
# The sample config allows 8 running requests and 64 waiting.
# Usage: scripts/chaos_queue_fill.sh

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/chaos_common.sh"

start_stack

echo "== slow all mocks to 1500 ms =="
for port in 9001 9002 9003; do
  curl -sS -m 5 -X POST -H "Content-Type: application/json" \
    -d '{"latency_ms":1500}' "http://127.0.0.1:$port/control" >/dev/null \
    || fail "could not slow mock on port $port"
done

echo "== sending 8 running + 64 waiting requests in the background =="
pids=()
for i in $(seq 1 72); do
  chat_status "$DEV_KEY" "fill $i" >"$TMP_DIR/req_$i.out" 2>/dev/null &
  pids+=($!)
done
sleep 0.6

echo "== queue depth while full-ish =="
metric "router_queue_depth"

echo "== extra request while the queue is full =="
status=$(chat_status "$DEV_KEY" "overflow")
echo "overflow status=$status"
echo "== metrics after overflow =="
metric "router_queue_depth"
metric "router_requests_total{route=\"chat-default\",backend=\"none\",status=\"503\"}"
decision_lines 1

echo "== waiting for the background requests to finish =="
for pid in "${pids[@]}"; do
  wait "$pid" 2>/dev/null || true
done
ok=0
rejected=0
for f in "$TMP_DIR"/req_*.out; do
  case "$(cat "$f")" in
    200) ok=$((ok + 1)) ;;
    503|429) rejected=$((rejected + 1)) ;;
  esac
done
echo "background requests: ok=$ok rejected=$rejected"

if [ "$status" = "503" ] || [ "$status" = "429" ]; then
  pass "queue filled, an extra request was rejected with $status ($ok served, $rejected rejected)"
else
  fail "extra request got status $status, expected 503 queue full"
fi
