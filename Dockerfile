# Build stage
FROM rust:1.83-slim-bookworm AS builder

WORKDIR /app

# Install build dependencies
RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

# Copy source code
COPY tvc/ ./tvc/
COPY tvchub-server/ ./tvchub-server/

# Build release binary
WORKDIR /app/tvchub-server
RUN cargo build --release

# Runtime stage
FROM debian:bookworm-slim

# Install runtime dependencies
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy binary from builder
COPY --from=builder /app/tvchub-server/target/release/tvchub-server /app/tvchub-server

# Copy templates
COPY --from=builder /app/tvchub-server/templates /app/templates

# Create repos directory (will be mounted as volume)
RUN mkdir -p /data/repos

ENV RUST_LOG=info

EXPOSE 3000

CMD ["/app/tvchub-server"]
