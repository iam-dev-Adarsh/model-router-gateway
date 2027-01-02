# Multi stage build for the gateway and the mock backend.
# Stage 1 builds both release binaries. Stage 2 copies them into a small image.

FROM rust:1-slim-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static
RUN cargo build --release --bin gateway --bin mock-backend

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /build/target/release/gateway /app/gateway
COPY --from=builder /build/target/release/mock-backend /app/mock-backend
COPY config ./config
ENV ROUTER_CONFIG=/app/config/router.docker.toml
EXPOSE 8080
CMD ["/app/gateway", "--config", "/app/config/router.docker.toml"]
