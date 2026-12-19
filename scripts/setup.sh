#!/usr/bin/env bash
# Local development setup for Sanchay.
# SQLite is embedded — there is no database server to install, initialise or run.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust is required (stable toolchain, https://rustup.rs)." >&2
  exit 1
fi

if [ ! -f .env ]; then
  cp .env.example .env
  echo "Created .env from .env.example"
else
  echo ".env already exists — leaving it untouched"
fi

echo
echo "Sanchay uses SQLite only (no PostgreSQL, no external services)."
echo
echo "Next steps:"
echo "  cargo run                 # starts on http://localhost:8080 and seeds demo data on first run"
echo "  cargo test                # runs the unit + integration tests"
echo
echo "Demo logins (password demo1234 for every account):"
echo "  Brand desk:   http://localhost:8080/brand/login   hello@maltandmoss.in"
echo "  Customer app: http://localhost:8080/login         meera.nair@example.com"
