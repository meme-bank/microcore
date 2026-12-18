# Multi-stage Containerfile for Podman Quadlets / Docker
# Build both minimal images from one workspace:
#   podman build --target api    -t localhost/membank-api:latest .
#   podman build --target worker -t localhost/membank-worker:latest .

FROM rust:1-slim-bookworm AS builder
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends pkg-config ca-certificates \
 && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release --bin membank-api --bin membank-worker

# --- Target 1: Stateless HTTP/GraphQL API ---
FROM debian:bookworm-slim AS api
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 membank

COPY --from=builder /app/target/release/membank-api /usr/local/bin/membank-api

USER 10001:10001
EXPOSE 8080
ENV BIND_ADDR=0.0.0.0:8080
ENTRYPOINT ["/usr/local/bin/membank-api"]

# --- Target 2: Background Worker & Operational CLI ---
FROM debian:bookworm-slim AS worker
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 membank

COPY --from=builder /app/target/release/membank-worker /usr/local/bin/membank-worker

USER 10001:10001
ENTRYPOINT ["/usr/local/bin/membank-worker"]
CMD ["daemon"]
