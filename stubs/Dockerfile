FROM rust:1.91-bookworm AS build
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY proto ./proto
COPY crates ./crates
COPY stubs ./stubs
# Every workspace member must be present for Cargo to load the workspace.
COPY services ./services
RUN cargo build --locked -p stubs
RUN mkdir -p /out \
    && cp target/debug/intent target/debug/gateway target/debug/runner target/debug/store /out/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/ /usr/local/bin/
