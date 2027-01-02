#!/usr/bin/env bash
# Chaos 2: open the mock-a breaker with failures, see it skipped, then close it
# again with a successful half-open probe.
# Usage: scripts/chaos_breaker_cycle.sh

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/chaos_common.sh"

# Quiet health checks so only request failures move the breaker during the test.
CHAOS_HEALTH_INTERVAL_MS=60000
start_stack

echo "== mock-a breaker state before =="
metric "router_breaker_state{backend=\"mock-a\"}"
metric "router_breaker_opens_total"

echo "== failing mock-a through /control =="
curl -sS -m 5 -X POST -H "Content-Type: application/json" \
  -d '{"error_rate":1.0}' http://127.0.0.1:9001/control >/dev/null || fail "could not patch mock-a"

# Two failed requests in a row (max_failures = 2) open the breaker.
for i in 1 2 3 4 5; do
  status=$(chat_status "$DEV_KEY" "failure $i")
  state=$(metric "router_breaker_state{backend=\"mock-a\"}" | awk '{print $2}')
  echo "request $i status=$status breaker=$state"
  if [ "$state" = "2" ]; then
    break
  fi
done

if ! metric "router_breaker_state{backend=\"mock-a\"}" | grep -q " 2$"; then
  fail "mock-a breaker did not open"
fi
echo "== breaker open: next request must skip mock-a =="
chat "$DEV_KEY" "while open"
decision_lines 2 | tail -n 1

echo "== recover mock-a and wait for half-open =="
curl -sS -m 5 -X POST http://127.0.0.1:9001/control/recover >/dev/null || fail "could not recover mock-a"
sleep 5.3

echo "== half-open probe request =="
chat "$DEV_KEY" "probe"
metric "router_breaker_state{backend=\"mock-a\"}"

if metric "router_breaker_state{backend=\"mock-a\"}" | grep -q " 0$" \
  && decision_lines 1 | grep -q '"probe":true'; then
  echo "== breaker closed again, opens total =="
  metric "router_breaker_opens_total{backend=\"mock-a\"}"
  pass "mock-a breaker opened with failures and closed after a good probe"
else
  fail "mock-a breaker did not close after the probe"
fi
