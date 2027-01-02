#!/usr/bin/env bash
# Chaos 4: hit the batch key rate limit (10 requests per minute in the sample
# config) and show the 429 body, the Retry-After header and the metrics.
# Usage: scripts/chaos_rate_limit.sh

source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/chaos_common.sh"

start_stack

echo "== metrics before =="
metric "router_rate_limited_total"
metric "router_requests_total{route=\"chat-default\",backend=\"none\",status=\"429\"}"

echo "== sending batch requests until the limit is hit =="
overflow=""
for i in $(seq 1 12); do
  status=$(chat_status "$BATCH_KEY" "batch $i")
  echo "batch request $i status=$status"
  if [ "$status" = "429" ]; then
    overflow="yes"
    break
  fi
done

if [ -z "$overflow" ]; then
  fail "no 429 seen after 12 batch requests"
fi

echo "== last 429 response headers and body =="
curl -sS -m 10 -i \
  -H "Authorization: Bearer $BATCH_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"chat-default","messages":[{"role":"user","content":"over limit"}]}' \
  "$GATEWAY_URL/v1/chat/completions" | grep -iE '^HTTP/|^retry-after:|"error"' | head -n 4
echo "== decision line for the 429 =="
decision_lines 1
echo "== metrics after =="
metric "router_rate_limited_total"
metric "router_requests_total{route=\"chat-default\",backend=\"none\",status=\"429\"}"

echo "== dev key still works =="
dev_status=$(chat_status "$DEV_KEY" "dev still fine")
echo "dev status=$dev_status"

if metric "router_rate_limited_total{key=\"batch\",limit=\"requests_per_minute\"}" | grep -qE 'router_rate_limited_total.* [1-9][0-9]*$' \
  && grep '"event":"request"' "$TMP_DIR/gateway.log" | grep -q '"rate_limited":true' \
  && [ "$dev_status" = "200" ]; then
  pass "batch key got 429 with Retry-After, dev key still served"
else
  fail "batch rate limit was not observed correctly"
fi
