#!/usr/bin/env bash
# Install model-router-gateway on a clean Ubuntu 22.04 or 24.04 machine.
# Needs only curl. Installs Rust when missing, builds the release binaries,
# walks through .env from .env.example and prints the next three commands.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required. Install it with: sudo apt-get update && sudo apt-get install -y curl" >&2
  exit 1
fi

# 1. Rust
if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust is not installed. Installing it with rustup..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
echo "Using $(cargo --version)"

# 2. Build
echo "Building release binaries..."
cargo build --release

# 3. .env
if [ ! -f .env ]; then
  cp .env.example .env
fi
echo
echo "Now set the secrets in .env."
echo "ROUTER_API_KEYS: KEY:NAME pairs, each key at least 8 characters."
read -r -p "ROUTER_API_KEYS [local-dev-key-1:dev,local-dev-key-2:batch]: " api_keys || true
read -r -p "ROUTER_ADMIN_PASSWORD (at least 8 characters) [change-me-admin]: " admin_password || true
read -r -p "ROUTER_KEY_MOCK_A (optional, empty for none): " key_a || true
api_keys=${api_keys:-local-dev-key-1:dev,local-dev-key-2:batch}
admin_password=${admin_password:-change-me-admin}
{
  echo "# Written by scripts/install.sh"
  echo "ROUTER_API_KEYS=$api_keys"
  echo "ROUTER_ADMIN_PASSWORD=$admin_password"
  echo "ROUTER_KEY_MOCK_A=$key_a"
  echo "ROUTER_KEY_MOCK_B="
  echo "ROUTER_KEY_MOCK_C="
} > .env
echo ".env written (it is gitignored)."

echo
echo "Next three commands:"
echo "  1. docker compose up --build -d"
echo "  2. curl -s http://127.0.0.1:8080/healthz"
echo "  3. curl -s http://127.0.0.1:8080/metrics"
