#!/usr/bin/env bash
# End-to-end smoke for the fake store (spec §13 chunk B).
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

if ! docker compose exec -T postgres pg_isready -U postgres -d harness >/dev/null 2>&1; then
  docker compose up -d postgres
fi
ready=0
for _ in $(seq 1 30); do
  if docker compose exec -T postgres pg_isready -U postgres -d harness >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 1
done
if [[ "$ready" -ne 1 ]]; then
  echo "postgres did not become ready" >&2
  exit 1
fi

export STORE_TONYS_ED25519_SEED="$(openssl rand -base64 32 | tr -d '\n')"
export STORE_LOOKALIKE_ED25519_SEED="$(openssl rand -base64 32 | tr -d '\n')"
export DATABASE_URL="${DATABASE_URL:-postgres://store_app:dev_store@127.0.0.1:5432/harness}"
export STORE_FAULT=
unset FAULT

cargo run --manifest-path services/store/Cargo.toml --bin store -- --smoke
