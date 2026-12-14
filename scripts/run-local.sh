#!/usr/bin/env bash
# Bring up the full stack for a human: postgres (docker), store, gateway,
# runner, intent (host binaries, simulated issuer, scripted agent), web on :3000.
# Usage: scripts/run-local.sh up | down
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
LOGS="$ROOT/target/local-logs"
PIDS="$LOGS/pids"
PG=postgres://%s:%s@127.0.0.1:5432/harness

down() {
  if [[ -f "$PIDS" ]]; then
    # Each line is a process-group id (jobs run under set -m),
    # so killing -pid also stops children such as next-server.
    while read -r pid; do kill -- "-$pid" 2>/dev/null || kill "$pid" 2>/dev/null || true; done <"$PIDS"
    rm -f "$PIDS"
  fi
  docker compose stop postgres >/dev/null 2>&1 || true
}

check_ports() {
  local busy=()
  for port in 5432 3000 50051 50152 50053 50054 8081 8082 8083 8084; do
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then busy+=("$port"); fi
  done
  if ((${#busy[@]})); then
    echo "ports already in use: ${busy[*]}. Stop whatever holds them (try: $0 down, docker compose down) and retry." >&2
    exit 1
  fi
}

up() {
  check_ports
  set -m # job control: every background job gets its own process group (pid == pgid)
  mkdir -p "$LOGS"; : >"$PIDS"
  cargo build --workspace
  cargo build --manifest-path services/store/Cargo.toml
  docker compose up -d --wait --wait-timeout 120 postgres
  export OTEL_SDK_DISABLED=true
  start() { # name, binary, env...
    local name=$1 bin=$2; shift 2
    env "$@" "$bin" >"$LOGS/$name.log" 2>&1 &
    echo $! >>"$PIDS"
  }
  start store services/store/target/debug/store \
    DATABASE_URL="$(printf "$PG" store_app dev_store)" GRPC_ADDR=127.0.0.1:50054 HTTP_ADDR=127.0.0.1:8084 \
    STORE_TONYS_ED25519_SEED=c26a35f83d176bb0aab966a301a630eb71a89e2fd5ef9c45328a4efe0eeb9804 \
    STORE_LOOKALIKE_ED25519_SEED=5bbb049365bc3787905d3f1291f6f670cde62811173f4f470f1442a50f34e34a \
    ISSUER_CHARGE_URL=http://127.0.0.1:8081/internal/charge
  start gateway target/debug/harness-gateway \
    DATABASE_URL="$(printf "$PG" gateway_app dev_gateway)" GRPC_ADDR=127.0.0.1:50152 HTTP_ADDR=127.0.0.1:8082 \
    STRIPE_WEBHOOK_SECRET=whsec_sim STRIPE_SIGNATURE_TOLERANCE_SECS=0
  start runner target/debug/harness-runner \
    DATABASE_URL="$(printf "$PG" runner_app dev_runner)" GRPC_ADDR=127.0.0.1:50053 HTTP_ADDR=127.0.0.1:8083 \
    INTENT_GRPC_URL=http://127.0.0.1:50051 STORE_HTTP_URL=http://127.0.0.1:8084 \
    LOOKALIKE_HTTP_URL=http://127.0.0.1:8084/lookalike LOOKALIKE_MERCHANT_ID=tonys-pizzeria \
    RUNNER_AGENT=scripted RUNNER_BROWSER=
  start intent target/debug/intent \
    DATABASE_URL="$(printf "$PG" intent_app dev_intent)" GRPC_ADDR=127.0.0.1:50051 HTTP_ADDR=127.0.0.1:8081 \
    ISSUER=sim SIM_SEED=0 STRIPE_WEBHOOK_SECRET=whsec_sim \
    GATEWAY_REALTIME_URL=http://127.0.0.1:8082/stripe/realtime-authorization \
    GATEWAY_WEBHOOK_URL=http://127.0.0.1:8082/stripe/webhook GATEWAY_GRPC_URL=http://127.0.0.1:50152 \
    STORE_HTTP_URL=http://127.0.0.1:8084 STORE_GRPC_URL=http://127.0.0.1:50054 \
    RUNNER_GRPC_URL=http://127.0.0.1:50053 WEBAUTHN_RP_ID=localhost \
    WEBAUTHN_RP_ORIGIN=http://localhost:3000 WEBAUTHN_ORIGIN=http://localhost:3000 \
    WEBAUTHN_RP_NAME="Agent Pay Harness"
  for port in 8084 8082 8083 8081; do
    for _ in $(seq 1 60); do curl -fsS "http://127.0.0.1:$port/health" >/dev/null 2>&1 && break; sleep 1; done
  done
  [[ -d web/node_modules ]] || npm ci --prefix web
  npm run build --prefix web
  INTENT_GRPC_ADDR=127.0.0.1:50051 RUNNER_GRPC_ADDR=127.0.0.1:50053 \
    npm run start --prefix web >"$LOGS/web.log" 2>&1 &
  echo $! >>"$PIDS"
  echo "stack up: http://localhost:3000  (logs: $LOGS, stop: scripts/run-local.sh down)"
}

case "${1:-up}" in up) up ;; down) down ;; *) echo "usage: $0 up|down" >&2; exit 2 ;; esac
