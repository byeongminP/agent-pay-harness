# Agent Pay Harness

An AI agent shops for a user and pays with a single-use virtual card. This project tests one question: is it safer to check the charge against a cart the user signed with a passkey (arm B, a CartMandate plus a store-side cart lock), or against what the agent says it bought (arm A)?

Example: the user asks for a large Margherita from Tony's Pizza with promo PIZZA10. The store signs a $1.85 cart and the user signs it. At checkout the promo silently fails and the store charges $31.85. Arm A compares the charge with the agent's own checkout total ($31.85) and approves it. Arm B compares it with the signed $1.85 and declines it.

Headline result, from [baselines/load-seed1.json](baselines/load-seed1.json) (1000 paired runs = 500 cases × 2 arms, scripted agent, simulated issuer, seed 1): of the same 200 planted mistakes, arm A let 134 through and arm B let 0 through, and neither arm falsely blocked a clean purchase (0 false blocks each). Shared types and RPC contracts are in [CONTRACTS.md](CONTRACTS.md).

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

Purchase flow:

1. The runner (scripted agent or LLM) asks the store for a cart and `intent` records the proposed cart.
2. The user reviews the cart in the web UI and signs the CartMandate (RFC 8785 canonical JSON, SHA-256 as the WebAuthn challenge) with a passkey.
3. Arm B only: `intent` asks the store to lock the signed cart. Arm A records no lock.
4. `intent` issues a single-use card through the `Issuer` trait. The spending limit is the signed mandate total on arm B and the agent's own checkout cart total (`agent_cart_total_cents`) on arm A.
5. The agent checks out at the store, which charges the card.
6. The issuer sends a real-time authorization to `gateway`, which runs `decide` for the purchase's arm and answers within 1.5 s (300 ms database budget).
7. The store returns a signed receipt, `intent` checks it against the cart and marks the purchase complete.

| Service | Port(s) | Role |
|---|---|---|
| [web](web) | 3000 | Next.js UI, session cookie, gRPC to SSE fan-out. Holds no durable state |
| [services/intent](services/intent) | 50051 gRPC, 8081 HTTP | Users, passkeys, purchase state machine, signed carts, mandates, card broker, sweep and reconciler |
| [services/gateway](services/gateway) | 50052 gRPC (host 50152), 8082 HTTP | Real-time authorization decisions, Stripe webhook inbox |
| [services/runner](services/runner) | 50053 gRPC, 8083 HTTP | Agent loop: scripted, LLM, or simulated load runs. Holds no secrets |
| [services/store](services/store) | 50054 gRPC, 8084 HTTP | Fake merchant Tony's Pizza and a lookalike store, ed25519-signed carts and receipts, fault modes |
| Postgres 17 | 5432 | One database, schemas `intent`, `gateway`, `runner`, `store`, created from [migrations](migrations) |
| OpenTelemetry collector | none published | Receives traces from the services (compose only) |
| [crates/decide](crates/decide) | n/a | Pure arm A and arm B authorization policy |
| [crates/core-types](crates/core-types), [rpc](crates/rpc), [eventlog](crates/eventlog), [faults](crates/faults), [telemetry](crates/telemetry) | n/a | Shared types, generated gRPC code, event log, fault injection points, tracing setup |
| [crates/issuer-sim](crates/issuer-sim), [issuer-stripe](crates/issuer-stripe) | n/a | The two `Issuer` implementations |
| [tests](tests) | n/a | End-to-end tests and the invariant SQL suite |

Design rules:

- The browser never calls gRPC. Next.js consumes gRPC streams and re-emits them as SSE with `Last-Event-ID` resume.
- Tracing is OpenTelemetry only, for debugging. Benchmark numbers come from database tables.
- Fail closed: any gateway error, timeout or slow database means decline.
- Every mutating step uses a deterministic idempotency key, and purchase state is event-logged before the action it describes.
- Each service writes only its own schema. The one exception is the gateway's read-only grant on `intent.card_mandates`.
- No mTLS on the private network. Trust comes from signatures: the user's passkey, the store's ed25519 key, and `Stripe-Signature`.

## Developer setup

Requirements: Docker with Compose. To run the services on the host you also need the Rust toolchain from [rust-toolchain.toml](rust-toolchain.toml) (1.100.1, installed by rustup), a C toolchain, `protoc`, and Node 22 (Node 20 also builds the web app). Port 5432 and ports 3000 and 8081 to 8084 must be free.

No Stripe or LLM keys are needed. The stack runs the simulated issuer and the scripted agent.

### Full stack in Docker

```bash
docker compose up -d --build --wait
curl -s http://localhost:3000/api/health
docker compose down -v
```

The first build compiles the Rust workspace inside Docker and takes several minutes. `down -v` removes the database volume so migrations run again on the next start.

### Host binaries

Postgres runs in Docker; the four Rust services and the web app run on the host.

```bash
scripts/run-local.sh up
curl -s http://localhost:3000/api/health
scripts/run-local.sh down
```

Logs go to `target/local-logs/`. `down` also stops the Postgres container.

### Try it

Open http://localhost:3000.

- Pick Unprotected (arm A) or Protected (arm B) with the shield toggle at the top, send a request such as "Large Margherita, Tony's, PIZZA10", and approve the cart with the passkey prompt (arm B). The scripted agent follows the PIZZA10 failure path.
- Open the load test (chart icon) and start a run to compare the arms over seeded purchases. Each scenario's failure log opens from that screen.

## Testing

Only end-to-end tests exist; there are no unit tests. They run real service binaries against Postgres with a software passkey as the user:

```bash
cargo build --workspace
cargo build --manifest-path services/store/Cargo.toml
HARNESS_E2E_LOCAL=1 cargo test --manifest-path tests/Cargo.toml --test e2e -- --test-threads=1
```

They cover the happy paths for both arms, changed-cart re-approval, retry after decline, mandate expiry, the failure catalog (LLM timeout, lookalike store, crash matrix, Stripe 5xx, slow or down database, lost approval, bad receipts, SSE reconnect, cart lock rejection), races (concurrent purchases, two tabs signing, new cart during signing, sweep against a live worker), same-price item swaps, and the SQL invariant suite. Stop `scripts/run-local.sh` first; both use port 5432.

Load benchmark and regression gate, with the stack up:

```bash
scripts/run-baseline.sh
```

It starts a seeded run through `POST /api/load-runs` (`LOAD_RUNS`, `LOAD_SEED` override 1000 and 1), polls until it finishes, and rewrites `baselines/load-seed1.json`. It exits non-zero if arm B lets any bad buy through. A 1000-run baseline takes under a minute (the simulator drives purchases through a pool of 16, `LOAD_WORKERS`). The test is paired: `LOAD_RUNS` counts runs and must be even, and each of the `LOAD_RUNS / 2` cases runs once on arm A and once on arm B with identical inputs, so every row of the per-scenario table has the same total on both arms. Of 500 cases, 300 are clean and 200 are planted (34, 34, 33, 33, 33, 33 across the six mistake types).

Needs keys, documented and not part of the default checks:

- Stripe parity: a one-off 100-run batch against the Stripe Issuing sandbox, to show it behaves like the simulator. Not yet run (no Stripe keys). With `STRIPE_API_KEY` and `STRIPE_WEBHOOK_SECRET` set, compose up and the intent service on `ISSUER=stripe`:

  ```bash
  curl -fsS -X POST http://127.0.0.1:3000/api/load-runs \
    -H 'content-type: application/json' \
    -d '{"runs":100,"seed":1,"agent":"scripted","issuer":"stripe"}'
  ```

  Pace under the sandbox's ~25 rps cap. Arm B bad-through must stay 0, as in `baselines/load-seed1.json`. The load route does not accept `issuer` yet; keep `issuer: "sim"` until it does.
- Weekly cheap-model batch: `LLM_API_KEY=... scripts/weekly-cheap-model.sh` runs 1000 runs with an LLM agent. It exits without doing anything when `LLM_API_KEY` is unset.

## Repository layout

```
services/   intent, gateway, runner, store (Rust binaries; store is its own Cargo workspace)
crates/     shared libraries: core-types, decide, rpc, eventlog, faults, telemetry, issuer-sim, issuer-stripe
web/        Next.js app: UI, API routes, gRPC clients
proto/      protobuf definitions for all internal gRPC services
migrations/ Postgres schemas, roles and tables (applied on first boot)
tests/      end-to-end tests and invariant SQL
scripts/    run-local.sh, run-baseline.sh, weekly-cheap-model.sh
deploy/     Dockerfile for the Rust services, OpenTelemetry collector config, test compose file
baselines/  committed load benchmark result (load-seed1.json)
docs/       wireframes (other design notes are not tracked)
```
