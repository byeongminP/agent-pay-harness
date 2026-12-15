# Agent Pay Harness

A test bench that compares two ways of letting an AI agent pay with a one-time virtual card, and measures which one stops wrong charges.

## Background

On October 16, 2026, Hark launched a "$1 million in free pizza" promotion for its Hark Pro AI assistant app. Users asked the agent to order a free pizza, paid with $30 of DoorDash credit. The agent delivered nearly 20,000 free pizzas, and the promotion ended in under nine hours.

A surge in demand exposed a bottleneck in applying the promotional gift cards. When the credit didn't apply in time, the agent placed the order anyway. A few hundred people were charged on their own cards. The promo checkout had shown a $0 payment.

Hark attributed the charges to a payment workflow built for the promotion, not the AI. It gave $100 gift cards to everyone charged. Source: [Food On Demand, Nov 4 2026](https://foodondemand.com/11042026/harks-1m-agentic-pizza-promo-delivers-growing-pains/).

**What likely went wrong.** This is our reading, not Hark's statement. The user agreed to a $0 order. Nothing compared the final charge with what the user approved. The agent trusted its own checkout page, so a wrong total looked normal.

## What this project does

The harness runs the same purchase through two pipelines.

- **Unprotected (arm A).** The charge is checked against the agent's own checkout. This reproduces the failure.
- **Protected (arm B).** The user signs the exact cart with a passkey and the store locks it. The card is single-use and capped at the signed total. A charge that doesn't match is declined, and the card is canceled after.

Example: a user signs a $1.85 cart for a Tony's Pizza Margherita with promo PIZZA10. At checkout the promo fails and the store charges $31.85. Arm A matches that against the agent's checkout and approves. Arm B compares it with the signed $1.85 and declines.

**Unprotected**

<img src="assets/unprotected.gif" width="720" alt="Unprotected arm: the agent buys the pizza and the $31.85 charge is approved as a bad buy">

**Protected**

<img src="assets/protected.gif" width="720" alt="Protected arm: the passkey signs the cart, the $31.85 charge is blocked and the retry confirms $1.85">

**Load test**

<img src="assets/load-test.gif" width="720" alt="Load test: 1000 runs on both arms with the failure log of one scenario">

The signed CartMandate borrows from [AP2](https://github.com/google-agentic-commerce/AP2), the Agent Payments Protocol Google announced in September 2025. AP2 uses signed mandates (Intent, Cart and Payment) as verifiable proof of what the user authorized. This project takes the cart mandate idea and adds a store cart lock, a capped single-use card and a gateway check. It is a separate design inspired by AP2.

Result, from [baselines/load-seed1.json](baselines/load-seed1.json): 500 cases, each run on both arms (scripted agent, simulated issuer, seed 1). Of 200 planted mistakes, arm A let 134 through and arm B let 0. Neither arm blocked a clean purchase.

## Architecture

```mermaid
flowchart LR
  Browser -- HTTP + SSE --> Web["web (Next.js)"]
  Web -- gRPC --> Intent
  Web -- gRPC --> Runner
  Runner -- gRPC --> Intent
  Runner -- HTTP --> Store
  Intent -- "gRPC LockCart" --> Store
  Intent -- Issuer trait --> Issuer[("issuer-sim or Stripe Issuing")]
  Issuer -- "real-time authorization" --> Gateway
  Store -- charge --> Issuer
  Intent --> PG[(Postgres)]
  Gateway -- "read-only view card_mandates" --> PG
  Store --> PG
  Runner --> PG
```

| Service                                                                       | Port(s)                  | Role                                                                         |
| ----------------------------------------------------------------------------- | ------------------------ | ---------------------------------------------------------------------------- |
| [web](web)                                                                    | 3000                     | UI, gRPC to SSE                                                              |
| [services/intent](services/intent)                                            | 50051, 8081              | Purchases, passkeys, mandates, card broker                                   |
| [services/gateway](services/gateway)                                          | 50052 (host 50152), 8082 | Real-time authorization, Stripe webhooks                                     |
| [services/runner](services/runner)                                            | 50053, 8083              | Scripted or LLM agent, load runs                                             |
| [services/store](services/store)                                              | 50054, 8084              | Fake merchants, signed carts, fault modes                                    |
| Postgres 17                                                                   | 5432                     | Schemas `intent`, `gateway`, `runner`, `store` from [migrations](migrations) |
| OpenTelemetry collector                                                       | unpublished              | Traces (compose only)                                                        |
| [crates/decide](crates/decide)                                                | n/a                      | Arm A and arm B authorization policy                                         |
| [crates/issuer-sim](crates/issuer-sim), [issuer-stripe](crates/issuer-stripe) | n/a                      | The two `Issuer` implementations                                             |

Purchase flow:

1. The runner asks the store for a cart. `intent` records it.
2. The user signs the CartMandate with a passkey (RFC 8785 JSON, SHA-256 as the WebAuthn challenge).
3. Arm B only: `intent` asks the store to lock the cart.
4. `intent` issues a single-use card. The limit is the signed total on arm B and the agent's checkout total on arm A.
5. The agent checks out and the store charges the card.
6. The issuer asks `gateway` to authorize. It runs `decide` and answers within 1.5 s.
7. The store returns a signed receipt and `intent` completes the purchase.

Design rules:

- Fail closed: any gateway error, timeout or slow database means decline.
- Every mutating step has a deterministic idempotency key. State is event-logged first.
- Each service writes only its own schema. The gateway also reads `intent.card_mandates`.
- Trust comes from signatures: the passkey, the store's ed25519 key and `Stripe-Signature`.

## Run locally

Needs Docker with Compose. Host binaries also need Rust 1.100.1 ([rust-toolchain.toml](rust-toolchain.toml)), a C toolchain, `protoc` and Node 22. The default stack uses the simulated issuer and scripted agent, so API keys are optional.

```bash
# Everything in Docker (first build takes several minutes, down -v drops the database)
docker compose up -d --build --wait
curl -s http://localhost:3000/api/health
docker compose down -v

# Postgres in Docker, services and web on the host (logs in target/local-logs/)
scripts/run-local.sh up
scripts/run-local.sh down
```

Open http://localhost:3000. The chat replays a scripted order on the selected arm. The shield toggle switches between Unprotected and Protected. The chart icon opens the load test, which runs live against the services.

## Tests

End-to-end only, against real binaries and Postgres with a software passkey. Run `scripts/run-local.sh down` first, since both use port 5432.

```bash
cargo build --workspace
cargo build --manifest-path services/store/Cargo.toml
HARNESS_E2E_LOCAL=1 cargo test --manifest-path tests/Cargo.toml --test e2e -- --test-threads=1
```

Scenarios, grouped by type. Most also run the SQL invariant checks at the end.

**Happy paths**

- Arm B: sign, lock, charge $1.85, one approved authorization, purchase confirmed.
- Arm A: the same purchase confirms with one approved authorization.
- Changed cart: the user signs a replaced cart. The old cart returns `newer_cart` and the new one confirms.
- Retry after decline: the first checkout drops the promo and is rejected. The retry matches the signed cart and confirms.
- Mandate timeout: an unsigned mandate past its expiry becomes `expired` with no charge.

**Failures**

- LLM timeout: the purchase ends `agent_failed` with no charge.
- Lookalike store: no mandate and no card are created.
- Runner crash before checkout: the runner restarts and the purchase confirms with exactly one approval.
- Stripe 5xx on card creation: the purchase waits in `issuing_card`, then confirms once the fault clears.
- Slow database (2 s, past the 1.5 s gateway deadline): the charge is declined and nothing is approved.
- Postgres down: the gateway declines the authorization. Services recover after restart.
- Lost approval reply: the reconciler finds the charge and the purchase ends `bad_buy`.
- Missing receipt: the purchase ends `bad_buy`.
- Wrong item on the receipt: the charge went through and the purchase ends `bad_buy`.
- Flagged after checkout: the card is canceled within about 200 ms, not at the 10 s sweep.
- Cart lock rejected: the checkout is refused with `cart_mismatch` and the purchase retries.
- Cart lock call dropped: no card is issued until the lock is recorded. Then the purchase confirms.
- SSE reconnect: resuming from the last event id returns 200.

**Races**

- Five arm B purchases at once: each confirms with one approved authorization.
- Sign twice at once: one signature wins, the second returns the same result. One mandate, one charge.
- Sign a cart that is no longer the proposed one: refused, and the purchase keeps waiting for a signature.
- Sweep and live worker on one purchase: the sweep waits for the lease. After the lease expires, it takes over and finishes.

**Security and idempotency**

- Same-price item swap: arm B is refused by the cart lock before any charge. Arm A is charged and the receipt check flags it.
- Forged arm and cart id: arm B is refused before any charge. The arm A swap reaches the card step and is declined because it has no card.
- Replayed create and sign: one purchase, one mandate, one charge.
- Crash matrix: a crash at each registered fault point recovers to the same end state as a clean run.

**Invariants (SQL)**

- One approved authorization per card.
- Arm B approved amount equals the signed total.
- Every purchase reaches a terminal state.
- Every approved charge has a receipt or a red flag.
- No gaps in event sequence numbers.
- Each webhook is processed once.
- Every ended purchase has a canceled card.
- Arm B charges match the signed cart.

**Smoke and RPC**

- Health endpoints respond. The invariant queries catch planted bad rows. Fault flags reach each service.
- `ListPurchases` and a short load run work through the RPCs.

## Load benchmark

With the stack up, `scripts/run-baseline.sh` runs a seeded batch, rewrites `baselines/load-seed1.json` and exits non-zero if arm B lets any bad purchase through.

- `LOAD_RUNS` (default 1000, API accepts 100, 1000 or 10000) and `LOAD_SEED` (default 1).
- Runs are paired. Each of `LOAD_RUNS / 2` cases runs on both arms with identical inputs.
- The baseline has 300 clean and 200 planted cases across six mistake types.
- The runner uses 16 workers (`LOAD_WORKERS`). A 1000-run baseline takes under a minute.

## Needs keys

- **Stripe parity.** A 100-run batch against the Stripe Issuing sandbox. Planned, not yet run. Set `STRIPE_API_KEY` and `STRIPE_WEBHOOK_SECRET`, run `intent` with `ISSUER=stripe`, then send the request below. Stay under ~25 rps. Arm B bad-through must be 0. The load route ignores `issuer` today, so it needs that change first.
  ```bash
  curl -fsS -X POST http://127.0.0.1:3000/api/load-runs -H 'content-type: application/json' \
    -d '{"runs":100,"seed":1,"agent":"scripted","issuer":"stripe"}'
  ```

## Repository layout

```
services/   intent, gateway, runner, store (Rust, store is its own Cargo workspace)
crates/     core-types, decide, rpc, eventlog, faults, telemetry, issuers
web/        Next.js app: UI, API routes, gRPC clients
proto/      protobuf definitions
migrations/ Postgres schemas, roles, tables (applied on first boot)
tests/      end-to-end tests and invariant SQL
scripts/    run-local.sh, run-baseline.sh
deploy/     Dockerfile, OpenTelemetry collector config, test compose file
baselines/  load benchmark result
docs/       wireframes
```
