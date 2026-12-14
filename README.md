# Agent Pay Harness: handoff bundle

- `docs/spec.md`: full design spec (source of truth)
- `docs/wireframes/`: final UI, screens 01–09 (PNG plus HTML/CSS) and `harness-wireframes.pdf`
- `PROMPT.md`: orchestrator and worker prompts for running the build in parallel

Wave 0 contracts are frozen. Read `CONTRACTS.md` before editing shared types. Open points are in `docs/QUESTIONS.md`.

## Build

```bash
cargo build --workspace
npm run build --prefix web
```

Rust 1.100.1 (`rust-toolchain.toml`). No unit tests.

## Run locally

Full stack for a human to inspect end to end: Postgres in Docker, the four Rust services (store, gateway, runner, intent) as host binaries with the simulated issuer and scripted agent, and the web app on http://localhost:3000. Needs Rust (per `rust-toolchain.toml`), `protoc`, Docker, and Node 20+.

```bash
infra/run-local.sh up      # builds, starts postgres + 4 services + web (logs in target/local-logs/)
curl -s http://127.0.0.1:3000/api/health
infra/run-baseline.sh      # optional: 1000-run seeded load test via the web server -> baselines/load-seed1.json
infra/run-local.sh down    # stop the services, web and postgres
```

Port 5432 must be free (stop any e2e test postgres first). The e2e test command is `HARNESS_E2E_LOCAL=1 cargo test --manifest-path tests/Cargo.toml --test e2e -- --test-threads=1` after `cargo build --workspace` and `cargo build --manifest-path services/store/Cargo.toml`.

Weekly cheap-model batch: `infra/weekly-cheap-model.sh` (skips without `LLM_API_KEY`). Stripe parity run: documented only, see `docs/stripe-parity.md`.

## Boot

```bash
docker compose up --build
```

Postgres applies `migrations/` on the first boot. The four Rust processes are canned gRPC stubs. The web process is an empty Next.js shell. Stripe keys are empty. Gateway gRPC listens on 50052 inside the compose network and is published on the host as `127.0.0.1:50152`.

Check a running stack:

```bash
docker compose exec intent intent --probe
docker compose exec gateway gateway --probe
docker compose exec runner runner --probe
docker compose exec store store --probe
curl -s http://127.0.0.1:3000/api/health
```

`docker compose down -v` drops the database so migrations run again.
