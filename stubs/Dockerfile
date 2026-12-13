FROM rust:1.100-bookworm AS build
WORKDIR /src
ENV CARGO_BUILD_JOBS=2
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY proto ./proto
COPY crates ./crates
COPY stubs ./stubs
# Workspace member services/gateway must be present for Cargo to load the
# workspace. The stub image still builds and runs only the stubs package.
COPY services ./services
RUN cargo build --locked -p stubs
RUN mkdir -p /out \
    && cp target/debug/intent target/debug/gateway target/debug/runner target/debug/store /out/

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/ /usr/local/bin/
USER nobody
