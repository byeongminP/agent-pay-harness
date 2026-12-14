# Frozen contracts

Wave 0 is frozen. The owner asked this run to finish without a human checkpoint, so these contracts are frozen as of this commit. A later change to `proto/`, `migrations/`, `crates/core-types`, `crates/faults`, `crates/rpc`, `crates/telemetry`, `deploy/otel-collector.yaml`, or `docker-compose.yml` is a PR labelled `contract-change` and waits for a person.

`docs/spec.md` is the source of truth. This file records the shapes C0 had to fix. Points the spec left open are in `docs/QUESTIONS.md` with the reading that was frozen.

## Processes

| Service | gRPC | HTTP | Schema role |
|---|---|---|---|
| intent | 50051 | 8081 `/health` | `intent_app` |
| gateway | 50052 (host map 50152) | 8082 `/health`, `/stripe/realtime-authorization`, `/stripe/webhook` | `gateway_app` |
| runner | 50053 | 8083 `/health` | `runner_app` |
| store | 50054 | 8084 `/health`, `POST /v1/checkout` | `store_app` |
| web | — | 3000 | none |
| postgres | — | 5432 database `harness` | `postgres` |
| otel-collector | 4317 | 4318 | traces only, no metrics pipeline |

Compose network: `harness`. No mTLS. Ports are published on `127.0.0.1` only. `STRIPE_API_KEY` and `STRIPE_WEBHOOK_SECRET` are empty placeholders. Stripe stays behind the `Issuer` trait.

The browser never calls gRPC. Next.js will consume the intent `WatchPurchase` stream and re-emit SSE. `after_seq` is the `Last-Event-ID`.

## Proto

`proto/harness.proto`, package `harness.v1`. Generated code is `crates/rpc`. Field numbers are frozen.

Services: `IntentService`, `RunnerService`, `StoreService`, `GatewayService`. Each stub also serves the standard gRPC health service.

W3 (contract-change) added, without renumbering existing fields:

| Service | RPC / field | Purpose |
|---|---|---|
| Intent | `ListPurchases` | Session purchase list for the web UI |
| Intent | `ApproveSimulated` | Complete `awaiting_signature` for `simulated=true` load purchases without WebAuthn |
| Intent | `EnsureSimUser` | Insert the load runner user if missing |
| Intent | `CreatePurchase.defer_runner` | Load owns the purchase loop; skip `StartPurchase` |
| Runner | `GetLoadRun` / `ListLoadRuns` | Read `runner.load_runs` for the load screen |

`ARM_UNSPECIFIED` and `PURCHASE_STATE_UNSPECIFIED` are invalid. Real servers reject them. Stubs are stateless and return the canned Tony's purchase.

Checkout is HTTP, not gRPC. `LockCart` is the store gRPC. The checkout JSON has `checkout_key`, `purchase_id`, `items`, `tax_cents`, `promo`, `total_cents`, `currency`. It has no `arm` and no `signed_cart_id`. Extra fields are ignored and must not be trusted.

A cart-lock refusal is HTTP 200 with `rejected_reason` set to `cart_mismatch` or `missing_lock` and `order_id` null. The same `checkout_key` returns that same body. A network failure is not 200.

`POST /stripe/realtime-authorization` returns `{"approved": false}` or `{"approved": true}` and nothing else in the stub. Async `POST /stripe/webhook` returns 200 with an empty body. Chunk E follows Stripe's schema once a webhook secret is set.

## Ids

Our ids are `{prefix}{ULID}` in Crockford base32:

| Id | Prefix |
|---|---|
| user | `usr_` |
| purchase | `pur_` |
| request | `req_` |
| signed cart | `cart_` |
| mandate | `mnd_` |
| order | `ord_` |
| load run | `run_` |

`card_id`, authorization ids, webhook event ids, and WebAuthn credential ids are opaque and stored verbatim. Merchant ids are slugs. The only frozen merchant id is `tonys-pizza`. The lookalike id is not frozen. Chunk B chooses it, and it must not be inserted into `intent.store_keys`.

## Money, hash, and time

Money is `i64` cents, currency `usd`. A cart total must equal the sum of line items, tax, and promo, and must be `>= 0`. Promo is omitted from canonical JSON when absent, not encoded as null.

Cart and receipt signatures are standard base64 (with padding) of the raw 64-byte ed25519 signature. Public keys are raw 32-byte `bytea`. Signing bytes are the JCS of the cart or receipt **without** `store_signature`. The mandate hash covers the mandate JCS **including** `store_signature`.

`mandate_hash` is lowercase hex of SHA-256 over the mandate's RFC 8785 JCS bytes. The WebAuthn challenge is the raw 32 bytes, carried in the ceremony as base64url without padding. Do not use the hex string as the challenge.

`expires_at` in canonical JSON is UTC with second precision: `YYYY-MM-DDTHH:MM:SSZ`. Mandate TTL is 10 minutes. A non-zero subsecond is rejected.

Canned Tony's mandate hash: `cff372aa5ae9d6834890abaeb3406214d81b04c3ac292209a2757beb64ef2463`. Challenge: `z_Nyqlrp1oNIkKuus0BiFNgbBMOsKSIJonV762TvJGM`. The canned store signature is 64 zero bytes and does not verify. `intent --print-canned` prints the canonical JSON.

## Purchase states

Non-terminal: `created`, `agent_running`, `awaiting_signature`, `locking_cart`, `issuing_card`, `card_issued`, `checking_out`, `retrying`, `awaiting_receipt`, `canceling_card`.

Terminal: `confirmed`, `bad_buy`, `expired`, `agent_failed`.

Legal edges are `PurchaseState::can_transition`. Both arms pass through `awaiting_signature`. UI words (Awaiting approval, Signed, Checking out…, Retrying, Confirmed, Blocked, Bad buy) are labels, not extra states. `retrying` is the state after a decline or cart-lock refusal, before the next checkout.

`events.seq` starts at 1 and has no gaps. The writer assigns it in the same transaction as the insert. `intent.events` is append-only.

## Idempotency keys

| Key | Form |
|---|---|
| Card create | `card:{purchase_id}` |
| Checkout | `{purchase_id}:{attempt_no}` |
| Event, once per purchase | `{purchase_id}:{event_type}` |
| Event, per attempt | `{purchase_id}:{attempt_no}:{event_type}` |
| Event, per external id | `{purchase_id}:{event_type}:{external_id}` |

Once per purchase: `purchase_created`, `agent_started`, `mandate_signed`, `lock_confirmed`, `card_requested`, `card_issued`, `card_canceled`, `expired`, `agent_failed`, `bad_buy_flagged`.

Per attempt: `checkout_started`, `checkout_rejected`, `checkout_completed`, `attempt_bumped`.

Per external id: `cart_proposed` (signed cart id), `receipt_posted` and `receipt_checked` (order id).

Cancel card has no idempotency key. Card and mandate stay the same when `attempt_no` increments.

## Spending limit

`spending_limit_cents(arm, mandate_total, agent_cart_total)` is mandate total for arm B and agent cart total for arm A. `purchases.agent_cart_total_cents` is the source of `card_mandates.agent_cart_total_cents`. The runner reports it with `ReportCheckoutCart` before the charge. See QUESTIONS for why arm A is not also capped at the signed total.

## LockCart

Idempotent per `purchase_id`. The same values return the recorded row. Different values do not overwrite; the real server returns `lock_conflict`. Arm B stores `signed_cart_id` and locks it. Arm A stores an empty `signed_cart_id` and applies no item lock. Checkout with no `cart_locks` row returns `missing_lock` for both arms. No card is issued until the lock is confirmed.

## Decide and Issuer

Traits live in `crates/core-types`. `Decide::decide` is pure. The gateway owns the 1.5s deadline and the 300ms DB budget. The policy text is on the trait. `Issuer` is `create_card`, `cancel_card`, `reveal_card`. `SensitiveCard`'s `Debug` redacts PAN and CVC. Do not log, trace, or store either.

## Timing

| Constant | Value |
|---|---|
| Sweep interval | 10s |
| Lease TTL | 45s |
| Lease renew | 15s |
| Mandate TTL | 10 min |
| Receipt flag | 5 min |
| Gateway deadline | 1500ms |
| Gateway DB budget | 300ms |
| LLM step / run | 30s / 3 min, 3 retries |

Lease owner is opaque text. A live worker renews before the TTL. The sweep claims with compare-and-set on `lease_owner` / `lease_until`.

## FAULT=

```
FAULT=<point>=<action>[,<point>=<action>...]
```

Actions: `crash`, `drop`, `delay:<milliseconds>`. Empty or unset arms nothing. Unknown points, duplicates, and bad actions fail process start (exit 2). `crash` exits 75 and Compose restarts the process. `drop` fails the call. `delay` waits, then continues.

Call `faults::hit(FaultPoint::...)`. The closed set is `FaultPoint::all()`. Adding a point is a contract change. Names:

`after:purchase_created`, `after:cart_proposed`, `after:mandate_signed`, `store:lock_cart`, `after:lock_confirmed`, `after:card_requested`, `issuer:create_card`, `after:card_issued`, `runner:before_checkout`, `after:store_checkout_sent`, `store:before_charge`, `gateway:db_query`, `gateway:before_reply`, `after:receipt_posted`, `gateway:webhook_inbox`, `after:card_canceled`, `after:sweep_claimed`.

## Scenario mix per 10,000 runs

Promo not applied 240, wrong pizza 180, cheaper pizza 150, lookalike store 130, double charge 60, injected page 50, clean 9190. Other run sizes use `scenario_counts`, largest remainder, deterministic. `runner.load_runs.scenario_mix` is that JSON object. `per_scenario` is an array of `{scenario, arm, caught, total}`.

## Stubs

`stubs/` is what Compose runs. Responses are canned and not persisted. `GetCard` returns PAN `0000000000000000` and CVC `000`. Do not log that response. Wave 2 replaces the processes. Until then, do not point Compose at unfinished services.

## Schema split

Each role can use only its schema. `gateway_app` may also `SELECT` `intent.card_mandates` and nothing else in `intent`. The view is not `security_invoker`. Lookup by `card_id` uses `intent.cards` primary key. `store.signed_carts` is immutable. `gateway.authorizations` has a unique partial index on `card_id WHERE approved`.
