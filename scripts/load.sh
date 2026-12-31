#!/usr/bin/env bash
# Send a few requests to a running gateway and print the HTTP status of each.
# Usage: scripts/load.sh
# Override with GATEWAY, API_KEY or MODEL environment variables.

set -u

GATEWAY="${GATEWAY:-http://127.0.0.1:8080}"
API_KEY="${API_KEY:-local-dev-key-1}"
MODEL="${MODEL:-chat-default}"

call() {
  local label="$1"
  shift
  local out
  out=$(curl -sS -m 15 -w '\nHTTP_STATUS:%{http_code}' "$@")
  local status
  status="${out##*HTTP_STATUS:}"
  printf '%-30s status=%s\n' "$label" "$status"
}

echo "gateway: $GATEWAY  model: $MODEL"

call "GET /healthz" "$GATEWAY/healthz"
call "GET /v1/models" -H "Authorization: Bearer $API_KEY" "$GATEWAY/v1/models"
call "chat non-stream" \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d "{\"model\":\"$MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"Hello router, which backend answers?\"}]}" \
  "$GATEWAY/v1/chat/completions"

echo "stream body (first 4 lines):"
STREAM_OUT=$(curl -sS -N -m 15 \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d "{\"model\":\"$MODEL\",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":\"Stream a short reply\"}]}" \
  "$GATEWAY/v1/chat/completions")
printf '%s\n' "$STREAM_OUT" | sed -n '1,4p'
printf '%s\n' "$STREAM_OUT" | grep -q 'data: \[DONE\]' && echo "stream ends with [DONE]" || echo "stream did not end with [DONE]"

call "chat stream" \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d "{\"model\":\"$MODEL\",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":\"Stream a short reply\"}]}" \
  "$GATEWAY/v1/chat/completions"
call "chat tool use" \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d "{\"model\":\"$MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"Look up order 42\"}],\"tools\":[{\"type\":\"function\",\"function\":{\"name\":\"lookup_order\",\"parameters\":{}}}]}" \
  "$GATEWAY/v1/chat/completions"
call "chat unknown model" \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"no-such-alias","messages":[{"role":"user","content":"hi"}]}' \
  "$GATEWAY/v1/chat/completions"
call "chat no API key" \
  -H "Content-Type: application/json" \
  -d "{\"model\":\"$MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}" \
  "$GATEWAY/v1/chat/completions"
