# syntax=docker/dockerfile:1

# Keep the relay container compiler aligned with rust-toolchain.toml and CI.
# A different compiler here can produce a binary that is not reproducible from
# the release workflow even when Cargo.lock is unchanged.
FROM rust:1.100.0-bookworm AS builder
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p tetherly-node --bin tetherly-relay

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --home-dir /nonexistent --shell /usr/sbin/nologin tetherly

COPY --from=builder /src/target/release/tetherly-relay /usr/local/bin/tetherly-relay

USER tetherly
# Metrics stay bound to 127.0.0.1:9090 inside the container for HEALTHCHECK only;
# pass `--metrics-listen 0.0.0.0:9090` together with a host loopback port map
# (e.g. `127.0.0.1:9090:9090`) if scraping metrics from the host.
EXPOSE 45721

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:9090/health || exit 1

ENTRYPOINT ["/usr/local/bin/tetherly-relay"]
CMD ["--listen", "0.0.0.0:45721", "--metrics-listen", "127.0.0.1:9090"]
