#!/usr/bin/env bash
# Smoke chunk D against Postgres with the frozen migrations applied.
# Defaults match docker-compose.yml (intent_app / gateway_app on 127.0.0.1:5432).
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

export INTENT_DATABASE_URL="${INTENT_DATABASE_URL:-postgres://intent_app:dev_intent@127.0.0.1:5432/harness}"
export GATEWAY_DATABASE_URL="${GATEWAY_DATABASE_URL:-postgres://gateway_app:dev_gateway@127.0.0.1:5432/harness}"

if ! pg_isready -h 127.0.0.1 -p 5432 >/dev/null 2>&1; then
  echo "Postgres is not accepting connections on 127.0.0.1:5432" >&2
  exit 1
fi

psql "$INTENT_DATABASE_URL" -v ON_ERROR_STOP=1 -c "SELECT 1 FROM intent.events LIMIT 0" >/dev/null
psql "$GATEWAY_DATABASE_URL" -v ON_ERROR_STOP=1 -c "SELECT 1 FROM gateway.processed_webhooks LIMIT 0" >/dev/null

cargo run -q -p eventlog --bin eventlog-smoke
