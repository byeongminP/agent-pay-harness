#!/usr/bin/env bash
# End-to-end smoke for the gateway. No unit tests. Requires Docker Postgres
# from this repo's compose file, python3, and curl.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT"

BIN="$ROOT/target/debug/harness-gateway"
SECRET="whsec_smoke_test_secret"
DATABASE_URL="postgres://gateway_app:dev_gateway@127.0.0.1:5432/harness"
GRPC_ADDR="127.0.0.1:15052"
HTTP_ADDR="127.0.0.1:18082"
HTTP="http://127.0.0.1:18082"
WORKDIR="$(mktemp -d)"
LOG="$WORKDIR/gateway.log"
LOG_ALL="$WORKDIR/gateway-all.log"
BODY="$WORKDIR/body"
SERVER_PID=""

export DATABASE_URL GRPC_ADDR HTTP_ADDR

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "missing $1" >&2
    exit 1
  }
}
need docker
need python3
need curl

fail() {
  echo "FAIL: $*" >&2
  echo "---- gateway log ----" >&2
  cat "$LOG" >&2 || true
  exit 1
}

stop_server() {
  if [[ -n "${SERVER_PID}" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  SERVER_PID=""
}

release_lock() {
  docker compose exec -T postgres psql -U postgres -d harness -v ON_ERROR_STOP=1 -c \
    "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE datname = 'harness' AND query ILIKE '%gateway-smoke-lock%' AND pid <> pg_backend_pid();" \
    >/dev/null 2>&1 || true
}

cleanup() {
  stop_server
  release_lock
}
trap cleanup EXIT

sql() {
  docker compose exec -T postgres psql -U postgres -d harness -v ON_ERROR_STOP=1 -Atqc "$1"
}

sql_gateway() {
  docker compose exec -T -e PGPASSWORD=dev_gateway postgres \
    psql -h 127.0.0.1 -U gateway_app -d harness -v ON_ERROR_STOP=1 -Atqc "$1"
}

start_server() {
  stop_server
  : >"$LOG"
  # shellcheck disable=SC2068
  env DATABASE_URL="$DATABASE_URL" GRPC_ADDR="$GRPC_ADDR" HTTP_ADDR="$HTTP_ADDR" "$@" \
    "$BIN" >"$LOG" 2>&1 &
  SERVER_PID=$!
  for _ in $(seq 1 50); do
    if curl -sf "$HTTP/health" >/dev/null 2>&1; then
      for _ in $(seq 1 25); do
        if grep -q "gateway schema checks passed" "$LOG"; then
          cat "$LOG" >>"$LOG_ALL"
          return 0
        fi
        sleep 0.05
      done
      fail "schema check did not pass"
    fi
    if ! kill -0 "$SERVER_PID" 2>/dev/null; then
      fail "gateway exited during startup"
    fi
    sleep 0.2
  done
  fail "gateway health timed out"
}

sign() {
  python3 - "$1" "$SECRET" <<'PY'
import hashlib, hmac, sys, time
body = open(sys.argv[1], "rb").read()
secret = sys.argv[2].encode()
ts = str(int(time.time()))
mac = hmac.new(secret, ts.encode() + b"." + body, hashlib.sha256).hexdigest()
sys.stdout.write(f"t={ts},v1={mac}")
PY
}

write_json() {
  local path="$1"
  shift
  printf '%s' "$1" >"$path"
}

# mode: raw | signed | bad
post() {
  local path="$1" file="$2" mode="$3"
  local -a headers=(-H "Content-Type: application/json")
  case "$mode" in
    signed)
      headers+=(-H "Stripe-Signature: $(sign "$file")")
      ;;
    bad)
      headers+=(-H "Stripe-Signature: t=$(date +%s),v1=0000000000000000000000000000000000000000000000000000000000000000")
      ;;
    raw) ;;
    *) fail "unknown post mode $mode" ;;
  esac
  curl -sS -o "$BODY" -w "%{http_code} %{time_total}" \
    "${headers[@]}" --data-binary @"$file" --max-time 8 \
    "$HTTP$path"
}

assert_http() {
  local meta="$1" expect_code="$2"
  local code="${meta%% *}"
  [[ "$code" == "$expect_code" ]] || fail "HTTP $code, expected $expect_code, body $(cat "$BODY")"
}

assert_approved() {
  local expect="$1"
  python3 -c 'import json,sys; body=json.load(open(sys.argv[1])); assert list(body)==["approved"] and body["approved"] is (sys.argv[2]=="true"), body' \
    "$BODY" "$expect" || fail "decision body $(cat "$BODY") expected approved=$expect"
}

assert_reason() {
  local id="$1" expect="$2"
  local got
  got="$(sql "SELECT reason FROM gateway.authorizations WHERE authorization_id = '$id'")"
  python3 -c 'import sys; assert sys.argv[1]==sys.argv[2], repr(sys.argv[1])' "$got" "$expect" \
    || fail "reason for $id"
  echo "ok reason $id"
}

echo "building gateway"
cargo build -p gateway --quiet

echo "starting postgres"
docker compose up -d --wait postgres

echo "checking gateway role"
if sql_gateway "SELECT purchase_id FROM intent.purchases LIMIT 1" >/dev/null 2>&1; then
  fail "gateway_app can read intent.purchases"
fi
got="$(sql_gateway "SELECT card_id FROM intent.card_mandates WHERE card_id = 'ic_does_not_exist'")"
[[ -z "$got" ]] || fail "unexpected card_mandates row"

echo "seeding card_mandates rows"
sql "
DELETE FROM gateway.processed_webhooks WHERE event_id LIKE 'evt_smoke%';
DELETE FROM gateway.authorizations WHERE card_id LIKE 'ic_smoke%' OR authorization_id LIKE 'iauth_%';
DELETE FROM intent.cards WHERE card_id LIKE 'ic_smoke%';
DELETE FROM intent.mandates WHERE mandate_id LIKE 'mnd_smoke%';
DELETE FROM intent.signed_carts WHERE signed_cart_id LIKE 'cart_smoke%';
DELETE FROM intent.purchases WHERE purchase_id LIKE 'pur_smoke%';
DELETE FROM intent.users WHERE user_id = 'usr_smoke';

INSERT INTO intent.users (user_id, display_name) VALUES ('usr_smoke', 'Smoke');

INSERT INTO intent.purchases (purchase_id, user_id, request_id, arm, state, agent_cart_total_cents, simulated)
VALUES
  ('pur_smoke_b1', 'usr_smoke', 'req_smoke_b1', 'B', 'card_issued', 3185, true),
  ('pur_smoke_b2', 'usr_smoke', 'req_smoke_b2', 'B', 'card_issued', 185, true),
  ('pur_smoke_a', 'usr_smoke', 'req_smoke_a', 'A', 'card_issued', 3185, true),
  ('pur_smoke_exp', 'usr_smoke', 'req_smoke_exp', 'B', 'card_issued', 185, true),
  ('pur_smoke_can', 'usr_smoke', 'req_smoke_can', 'B', 'card_issued', 185, true),
  ('pur_smoke_deadline', 'usr_smoke', 'req_smoke_deadline', 'B', 'card_issued', 185, true),
  ('pur_smoke_lock', 'usr_smoke', 'req_smoke_lock', 'B', 'card_issued', 185, true);

INSERT INTO intent.signed_carts (signed_cart_id, purchase_id, merchant_id, cart_json, store_signature, total_cents)
SELECT 'cart_' || suffix, 'pur_' || suffix, 'tonys-pizza', '{}'::jsonb, 'sig', 185
FROM (VALUES
  ('smoke_b1'), ('smoke_b2'), ('smoke_a'), ('smoke_exp'), ('smoke_can'), ('smoke_deadline'), ('smoke_lock')
) AS v(suffix);

INSERT INTO intent.mandates (
  mandate_id, purchase_id, signed_cart_id, canonical_json, mandate_hash,
  passkey_signature, total_cents, merchant_id, expires_at
)
SELECT
  'mnd_' || suffix,
  'pur_' || suffix,
  'cart_' || suffix,
  '{}',
  repeat('ab', 32),
  '{}'::jsonb,
  185,
  'tonys-pizza',
  CASE WHEN suffix = 'smoke_exp' THEN now() - interval '1 minute' ELSE now() + interval '10 minutes' END
FROM (VALUES
  ('smoke_b1'), ('smoke_b2'), ('smoke_a'), ('smoke_exp'), ('smoke_can'), ('smoke_deadline'), ('smoke_lock')
) AS v(suffix);

INSERT INTO intent.cards (card_id, purchase_id, issuer, last4, spending_limit_cents, merchant_lock, status)
VALUES
  ('ic_smoke_b1', 'pur_smoke_b1', 'sim', '4242', 185, 'tonys-pizza', 'active'),
  ('ic_smoke_b2', 'pur_smoke_b2', 'sim', '4242', 185, 'tonys-pizza', 'active'),
  ('ic_smoke_a', 'pur_smoke_a', 'sim', '4242', 3185, 'tonys-pizza', 'active'),
  ('ic_smoke_exp', 'pur_smoke_exp', 'sim', '4242', 185, 'tonys-pizza', 'active'),
  ('ic_smoke_can', 'pur_smoke_can', 'sim', '4242', 185, 'tonys-pizza', 'canceled'),
  ('ic_smoke_deadline', 'pur_smoke_deadline', 'sim', '4242', 185, 'tonys-pizza', 'active'),
  ('ic_smoke_lock', 'pur_smoke_lock', 'sim', '4242', 185, 'tonys-pizza', 'active');
"

view_count="$(sql "SELECT count(*) FROM intent.card_mandates WHERE card_id LIKE 'ic_smoke%'")"
[[ "$view_count" == "7" ]] || fail "card_mandates seed count $view_count"

sim() {
  local id="$1" card="$2" amount="$3" merchant="$4"
  write_json "$WORKDIR/req.json" \
    "{\"authorization_id\":\"$id\",\"card_id\":\"$card\",\"amount_cents\":$amount,\"currency\":\"usd\",\"merchant\":\"$merchant\"}"
}

echo "unsigned simulator approval"
start_server
sim iauth_nosig_ok ic_smoke_b1 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" raw)"
assert_http "$meta" 200
assert_approved true
assert_reason iauth_nosig_ok ok

echo "signed requests"
start_server STRIPE_WEBHOOK_SECRET="$SECRET"

echo "bad signature"
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" bad)"
assert_http "$meta" 400
[[ -z "$(cat "$BODY")" ]] || fail "bad signature wrote a body"

echo "replay"
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved true
count="$(sql "SELECT count(*) FROM gateway.authorizations WHERE authorization_id = 'iauth_nosig_ok'")"
[[ "$count" == "1" ]] || fail "replay inserted another row"

echo "second approval declined"
sim iauth_b_dup ic_smoke_b1 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_b_dup duplicate

echo "amount mismatch before any approval on the card"
sim iauth_b_amt ic_smoke_b2 3185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_b_amt $'$31.85 ≠ $1.85'

echo "lookalike merchant"
sim iauth_lookalike ic_smoke_b2 185 "Tonys Pizza Lookalike"
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_lookalike merchant_mismatch
merchant="$(sql "SELECT merchant FROM gateway.authorizations WHERE authorization_id = 'iauth_lookalike'")"
[[ "$merchant" == "tonys-pizza-lookalike" ]] || fail "lookalike slug [$merchant]"

echo "non-usd"
write_json "$WORKDIR/req.json" \
  '{"authorization_id":"iauth_eur","card_id":"ic_smoke_b2","amount_cents":185,"currency":"eur","merchant":"tonys-pizza"}'
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_eur invalid_argument

echo "stripe realtime shape"
write_json "$WORKDIR/req.json" \
  '{"id":"evt_smoke_rt","object":"event","type":"issuing_authorization.request","data":{"object":{"id":"iauth_stripe_ok","object":"issuing.authorization","amount":0,"currency":"usd","status":"pending","card":{"id":"ic_smoke_b2"},"merchant_data":{"name":"Tony'\''s Pizza"},"pending_request":{"amount":185,"currency":"usd"}}}}'
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved true
merchant="$(sql "SELECT merchant FROM gateway.authorizations WHERE authorization_id = 'iauth_stripe_ok'")"
[[ "$merchant" == "tonys-pizza" ]] || fail "stripe merchant [$merchant]"
amount="$(sql "SELECT amount_cents FROM gateway.authorizations WHERE authorization_id = 'iauth_stripe_ok'")"
[[ "$amount" == "185" ]] || fail "used amount 0 instead of pending_request"

echo "async event posted to the realtime route"
write_json "$WORKDIR/req.json" \
  '{"id":"evt_smoke_wrong","type":"issuing_authorization.updated","data":{"object":{"id":"iauth_wrong_route","object":"issuing.authorization","status":"closed"}}}'
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 400
count="$(sql "SELECT count(*) FROM gateway.authorizations WHERE authorization_id = 'iauth_wrong_route'")"
[[ "$count" == "0" ]] || fail "realtime route stored an async event"

echo "arm A amount mismatch before the matching charge"
sim iauth_a_bad ic_smoke_a 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_a_bad $'$1.85 ≠ $31.85'

echo "arm A matches the agent cart, including a different merchant"
sim iauth_a_ok ic_smoke_a 3185 other-store
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved true
assert_reason iauth_a_ok ok

echo "expired mandate"
sim iauth_exp ic_smoke_exp 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_exp mandate_expired

echo "canceled card"
sim iauth_can ic_smoke_can 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
assert_reason iauth_can card_not_active

echo "unknown card"
sim iauth_missing ic_missing 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
count="$(sql "SELECT count(*) FROM gateway.authorizations WHERE authorization_id = 'iauth_missing'")"
[[ "$count" == "0" ]] || fail "unknown card was stored"

echo "webhook sets final_status and ignores an older pending event"
write_json "$WORKDIR/hook.json" \
  '{"id":"evt_smoke_closed","type":"issuing_authorization.updated","data":{"object":{"id":"iauth_nosig_ok","object":"issuing.authorization","status":"closed","approved":true}}}'
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 200
[[ -z "$(cat "$BODY")" ]] || fail "webhook body was not empty"
status="$(sql "SELECT final_status FROM gateway.authorizations WHERE authorization_id = 'iauth_nosig_ok'")"
[[ "$status" == "closed" ]] || fail "final_status [$status]"

write_json "$WORKDIR/hook.json" \
  '{"id":"evt_smoke_pending","type":"issuing_authorization.updated","data":{"object":{"id":"iauth_nosig_ok","object":"issuing.authorization","status":"pending"}}}'
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 200
status="$(sql "SELECT final_status FROM gateway.authorizations WHERE authorization_id = 'iauth_nosig_ok'")"
[[ "$status" == "closed" ]] || fail "pending overwrote closed ($status)"

write_json "$WORKDIR/hook.json" \
  '{"id":"evt_smoke_closed","type":"issuing_authorization.updated","data":{"object":{"id":"iauth_nosig_ok","object":"issuing.authorization","status":"closed"}}}'
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 200
count="$(sql "SELECT count(*) FROM gateway.processed_webhooks WHERE event_id = 'evt_smoke_closed'")"
[[ "$count" == "1" ]] || fail "duplicate webhook count $count"

write_json "$WORKDIR/hook.json" \
  '{"id":"evt_smoke_reversed","type":"issuing_authorization.updated","data":{"object":{"id":"iauth_nosig_ok","object":"issuing.authorization","status":"reversed"}}}'
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 200
status="$(sql "SELECT final_status FROM gateway.authorizations WHERE authorization_id = 'iauth_nosig_ok'")"
[[ "$status" == "reversed" ]] || fail "reversed status [$status]"

echo "webhook for an unknown authorization is not acked"
write_json "$WORKDIR/hook.json" \
  '{"id":"evt_smoke_missing","type":"issuing_authorization.updated","authorization_id":"iauth_unknown","status":"closed"}'
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 503
count="$(sql "SELECT count(*) FROM gateway.processed_webhooks WHERE event_id = 'evt_smoke_missing'")"
[[ "$count" == "0" ]] || fail "missing authorization was inboxed"

echo "gRPC get and list"
row="$("$BIN" --get iauth_nosig_ok)"
python3 -c 'import json,sys; row=json.loads(sys.argv[1]); assert row["approved"] is True and row["arm"]=="B" and row["amount_cents"]==185 and row["final_status"]=="reversed" and row["merchant"]=="tonys-pizza", row' \
  "$row" || fail "get authorization"
listed="$("$BIN" --list pur_smoke_b1)"
python3 -c 'import json,sys; body=json.loads(sys.argv[1]); ids={row["authorization_id"] for row in body["authorizations"]}; assert "iauth_nosig_ok" in ids and "iauth_b_dup" in ids, body' \
  "$listed" || fail "list authorizations"
if "$BIN" --get iauth_not_there >/dev/null 2>&1; then
  fail "missing authorization returned success"
fi
"$BIN" --probe >/dev/null

echo "reply is sent only after the row is stored"
start_server STRIPE_WEBHOOK_SECRET="$SECRET" FAULT="gateway:before_reply=drop"
sim iauth_reply_drop ic_smoke_b1 3185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 503
assert_reason iauth_reply_drop duplicate
approved="$(sql "SELECT approved::text FROM gateway.authorizations WHERE authorization_id = 'iauth_reply_drop'")"
[[ "$approved" == "false" ]] || fail "dropped reply stored an approval"

echo "deadline declines and is replayed"
start_server STRIPE_WEBHOOK_SECRET="$SECRET" FAULT="gateway:db_query=delay:1700"
sim iauth_deadline ic_smoke_deadline 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
elapsed="${meta##* }"
python3 -c 'import sys; t=float(sys.argv[1]); assert t >= 1.5, t' "$elapsed" || fail "deadline returned too fast ($elapsed)"
row="$(sql "SELECT approved::text || '|' || reason || '|' || deadline_hit::text FROM gateway.authorizations WHERE authorization_id = 'iauth_deadline'")"
[[ "$row" == "false|deadline_exceeded|true" ]] || fail "deadline row [$row]"
decide_ms="$(sql "SELECT decide_ms FROM gateway.authorizations WHERE authorization_id = 'iauth_deadline'")"
python3 -c 'import sys; assert int(sys.argv[1]) >= 1500, sys.argv[1]' "$decide_ms" || fail "decide_ms $decide_ms"

start_server STRIPE_WEBHOOK_SECRET="$SECRET"
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
assert_http "$meta" 200
assert_approved false
hit="$(sql "SELECT deadline_hit::text FROM gateway.authorizations WHERE authorization_id = 'iauth_deadline'")"
[[ "$hit" == "true" ]] || fail "replay cleared deadline_hit"

echo "database query timeout fails closed"
docker compose exec -T postgres psql -U postgres -d harness -c \
  "BEGIN; LOCK TABLE gateway.authorizations IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(30) /* gateway-smoke-lock */; ROLLBACK;" \
  >/tmp/gateway-smoke-lock.log 2>&1 &
for _ in $(seq 1 50); do
  n="$(sql "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'gateway' AND c.relname = 'authorizations' AND l.granted AND l.mode = 'AccessExclusiveLock'")"
  [[ "$n" != "0" ]] && break
  sleep 0.1
done
n="$(sql "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'gateway' AND c.relname = 'authorizations' AND l.granted AND l.mode = 'AccessExclusiveLock'")"
[[ "$n" != "0" ]] || fail "could not lock authorizations"
sim iauth_lock ic_smoke_lock 185 tonys-pizza
meta="$(post /stripe/realtime-authorization "$WORKDIR/req.json" signed)"
release_lock
assert_http "$meta" 200
assert_approved false
elapsed="${meta##* }"
python3 -c 'import sys; t=float(sys.argv[1]); assert t < 1.2, t' "$elapsed" || fail "query timeout took ${elapsed}s"
count="$(sql "SELECT count(*) FROM gateway.authorizations WHERE authorization_id = 'iauth_lock'")"
[[ "$count" == "0" ]] || fail "timed-out read stored a row"

echo "inbox drop does not ack"
start_server STRIPE_WEBHOOK_SECRET="$SECRET" FAULT="gateway:webhook_inbox=drop"
write_json "$WORKDIR/hook.json" \
  '{"id":"evt_smoke_drop","type":"issuing_authorization.updated","data":{"object":{"id":"iauth_nosig_ok","object":"issuing.authorization","status":"pending"}}}'
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 503
count="$(sql "SELECT count(*) FROM gateway.processed_webhooks WHERE event_id = 'evt_smoke_drop'")"
[[ "$count" == "0" ]] || fail "dropped webhook was stored"
start_server STRIPE_WEBHOOK_SECRET="$SECRET"
meta="$(post /stripe/webhook "$WORKDIR/hook.json" signed)"
assert_http "$meta" 200
count="$(sql "SELECT count(*) FROM gateway.processed_webhooks WHERE event_id = 'evt_smoke_drop'")"
[[ "$count" == "1" ]] || fail "retried webhook was not stored"
status="$(sql "SELECT final_status FROM gateway.authorizations WHERE authorization_id = 'iauth_nosig_ok'")"
[[ "$status" == "reversed" ]] || fail "pending inbox replaced reversed ($status)"

echo "invariants"
bad="$(sql "SELECT card_id FROM gateway.authorizations WHERE approved AND card_id LIKE 'ic_smoke%' GROUP BY card_id HAVING count(*) > 1")"
[[ -z "$bad" ]] || fail "more than one approval: $bad"
bad="$(sql "SELECT a.authorization_id FROM gateway.authorizations a JOIN intent.card_mandates m ON m.card_id = a.card_id WHERE a.card_id LIKE 'ic_smoke%' AND a.approved AND m.arm = 'B' AND a.amount_cents <> m.mandate_total_cents")"
[[ -z "$bad" ]] || fail "arm B approved the wrong amount: $bad"
bad="$(sql "SELECT a.authorization_id FROM gateway.authorizations a JOIN intent.card_mandates m ON m.card_id = a.card_id WHERE a.card_id LIKE 'ic_smoke%' AND a.approved AND m.arm = 'A' AND a.amount_cents IS DISTINCT FROM m.agent_cart_total_cents")"
[[ -z "$bad" ]] || fail "arm A approved the wrong amount: $bad"

if grep -F "$SECRET" "$LOG_ALL" >/dev/null; then
  fail "webhook secret appeared in the log"
fi

echo "smoke ok"
