FROM rust:1.94.0-slim-trixie@sha256:f7bf1c266d9e48c8d724733fd97ba60464c44b743eb4f46f935577d3242d81d0 AS builder

WORKDIR /app
ARG CARGO_BUILD_JOBS=1
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    CARGO_INCREMENTAL=0 \
    CARGO_TARGET_DIR=/app/target \
    LIBSQLITE3_SYS_USE_PKG_CONFIG=1

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates libclang-dev libsqlite3-dev libssl-dev libz3-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*

# .dockerignore limits the context to the two binaries and their embedded portals.
COPY . .
RUN cargo build --locked --release --bin anvil \
    && cargo build --locked --release --manifest-path services/proof-market/Cargo.toml

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl libsqlite3-0 libssl3t64 libz3-4 \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0700 /data

WORKDIR /app
COPY --from=builder /app/target/release/anvil /app/target/release/proof-market /usr/local/bin/
ENV RUST_LOG=info \
    DATABASE_URL=sqlite:///data/anvil.db?mode=rwc \
    ANVIL_BIN=/usr/local/bin/anvil \
    ANVIL_MARKET_DB=/data/market.db \
    PROOF_MARKET_ADDR=0.0.0.0:8000
USER 10001:10001
EXPOSE 4242 8000
CMD ["anvil", "saas", "--port", "4242"]
