#!/usr/bin/env bash
# Shared helpers for the chaos scripts. Source this file, do not run it.
#
# Each script starts its own three mock backends on 9001, 9002, 9003 and a
# gateway on 8080, using config/router.toml. If those ports are busy the start
# fails with a clear message. Set KEEP=1 to keep the processes after the run.

set -u

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GATEWAY_URL="http://127.0.0.1:8080"
DEV_KEY="local-dev-key-1"
BATCH_KEY="local-dev-key-2"
ADMIN_USER="admin"
ADMIN_PASSWORD="change-me-admin"
TMP_DIR="$(mktemp -d)"
PIDS=()

if [ -x "$ROOT/target/release/gateway" ] && [ -x "$ROOT/target/release/mock-backend" ]; then
  BIN_DIR="$ROOT/target/release"
elif [ -x "$ROOT/target/debug/gateway" ] && [ -x "$ROOT/target/debug/mock-backend" ]; then
  BIN_DIR="$ROOT/target/debug"
else
  echo "FAIL: build first with: cargo build (or cargo build --release)"
  exit 1
fi

cleanup() {
  if [ "${KEEP:-0}" = "1" ]; then
    echo "KEEP=1: processes left running. Temp dir: $TMP_DIR"
    return
  fi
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

pass() {
  echo "PASS: $1"
  exit 0
}

wait_url() {
  local url="$1"
  local what="$2"
  local i
  for i in $(seq 1 100); do
    if curl -fsS -m 2 "$url" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  fail "timed out waiting for $what at $url"
}

start_stack() {
  "$BIN_DIR/mock-backend" --name mock-a --port 9001 >"$TMP_DIR/mock-a.log" 2>&1 &
  PIDS+=($!)
  "$BIN_DIR/mock-backend" --name mock-b --port 9002 >"$TMP_DIR/mock-b.log" 2>&1 &
  PIDS+=($!)
  "$BIN_DIR/mock-backend" --name mock-c --port 9003 >"$TMP_DIR/mock-c.log" 2>&1 &
  PIDS+=($!)
  wait_url "http://127.0.0.1:9001/health" "mock-a"
  wait_url "http://127.0.0.1:9002/health" "mock-b"
  wait_url "http://127.0.0.1:9003/health" "mock-c"
  local config_path="$ROOT/config/router.toml"
  if [ -n "${CHAOS_HEALTH_INTERVAL_MS:-}" ]; then
    sed "s/health_interval_ms = 2000/health_interval_ms = ${CHAOS_HEALTH_INTERVAL_MS}/g" \
      "$ROOT/config/router.toml" >"$TMP_DIR/router.toml"
    config_path="$TMP_DIR/router.toml"
  fi
  ROUTER_API_KEYS="${DEV_KEY}:dev,${BATCH_KEY}:batch" \
  ROUTER_ADMIN_PASSWORD="${ADMIN_PASSWORD}" \
    "$BIN_DIR/gateway" --config "$config_path" >"$TMP_DIR/gateway.log" 2>&1 &
  PIDS+=($!)
  wait_url "$GATEWAY_URL/healthz" "gateway"
  sleep 2.2
}

# Send one chat request and print status and backend from the reply.
chat() {
  local key="$1"
  local text="$2"
  local out
  out=$(curl -sS -m 10 -w '\n%{http_code}' \
    -H "Authorization: Bearer $key" \
    -H "Content-Type: application/json" \
    -d "{\"model\":\"chat-default\",\"messages\":[{\"role\":\"user\",\"content\":\"$text\"}]}" \
    "$GATEWAY_URL/v1/chat/completions")
  local status
  status=$(printf '%s' "$out" | tail -n 1)
  local body
  body=$(printf '%s' "$out" | sed '$d')
  local backend
  backend=$(printf '%s' "$body" | grep -o '"content":"[^"]*"' | head -n 1 | cut -d: -f2-)
  printf 'status=%s reply=%s\n' "$status" "${backend:-none}"
}

chat_status() {
  curl -sS -m 10 -o /dev/null -w '%{http_code}' \
    -H "Authorization: Bearer $1" \
    -H "Content-Type: application/json" \
    -d "{\"model\":\"chat-default\",\"messages\":[{\"role\":\"user\",\"content\":\"$2\"}]}" \
    "$GATEWAY_URL/v1/chat/completions"
}

decision_lines() {
  grep '"event":"request"' "$TMP_DIR/gateway.log" | tail -n "${1:-3}"
}

metric() {
  curl -sS -m 5 "$GATEWAY_URL/metrics" | grep "$1" || true
}

admin_status() {
  curl -sS -m 5 -u "${ADMIN_USER}:${ADMIN_PASSWORD}" "$GATEWAY_URL/admin/api/status"
}
