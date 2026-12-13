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
