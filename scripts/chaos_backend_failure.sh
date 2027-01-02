#!/usr/bin/env bash
# Chaos 1: fail mock-a through /control, show fallback, then recover it.
# Prints decision lines and metrics before and after.
# Usage: scripts/chaos_backend_failure.sh

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/chaos_common.sh"

start_stack

echo "== before: normal request =="
chat "$DEV_KEY" "hello router"
echo "== before: metrics =="
metric "router_requests_total"
metric "router_retries_total"
metric "router_breaker_state"

echo "== failing mock-a through /control =="
curl -sS -m 5 -X POST -H "Content-Type: application/json" \
  -d '{"error_rate":1.0}' http://127.0.0.1:9001/control >/dev/null || fail "could not patch mock-a"

echo "== after: requests with mock-a failing until mock-a is picked and skipped =="
for i in 1 2 3 4 5 6; do
  result=$(chat "$DEV_KEY" "hello router $i")
  echo "request $i: $result"
  if decision_lines 1 | grep -q '"fallbacks_tried":\["mock-a"\]'; then
    break
  fi
done
echo "== after: last decision lines =="
decision_lines 2

echo "== after: metrics =="
metric "router_requests_total"
metric "router_retries_total"
metric "router_breaker_opens_total"

echo "== recover mock-a =="
curl -sS -m 5 -X POST http://127.0.0.1:9001/control/recover >/dev/null || fail "could not recover mock-a"

if decision_lines 1 | grep -q '"fallbacks_tried":\["mock-a"\]' \
  && decision_lines 1 | grep -q '"backend":"mock-b"' \
  && metric "router_retries_total" | grep -q 'backend="mock-a"} 1'; then
  pass "mock-a failed, request fell back to mock-b and retries counter moved"
else
  fail "fallback after mock-a failure was not observed"
fi
