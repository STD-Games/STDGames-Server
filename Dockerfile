# Builder: the exact toolchain of rust-toolchain.toml, on the same Debian as the
# runtime image so the binary links against the same glibc.
FROM rust:1.100.0-slim-trixie AS builder
WORKDIR /src

# Dependencies first: this layer is rebuilt only when Cargo.toml/Cargo.lock change.
# rust-toolchain.toml is left out on purpose: the image already has 1.100.0,
# and the file would make rustup download rustfmt and clippy for nothing.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
# Make cargo see the real sources as newer than the placeholder build.
RUN touch src/main.rs src/lib.rs \
    && cargo build --release --locked

FROM debian:trixie-slim

# ca-certificates: outbound HTTPS to Steam, IGDB and YouTube.
# busybox: its `wget` runs the HEALTHCHECK (~1 MB, no extra libraries;
# curl would pull in a dozen shared libraries).
# Versions are not pinned: Debian replaces them on every point release, so a
# pin would break the build without making it more reproducible.
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates busybox \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --user-group --no-create-home --home-dir /data stdg \
    && mkdir -p /data/resources /data/config /data/config-history /data/admin \
    && chmod 700 /data/admin \
    && chown -R stdg:stdg /data

COPY --from=builder /src/target/release/stdgames-server /usr/local/bin/stdgames-server

# Secrets (IGDB_ID, IGDB_SECRET, STEAM_KEY, STDG_GAMEFETCH_ADMIN_KEY) come at
# run time, never from the image.
ENV STDG_SERVER_LISTEN=0.0.0.0:3000 \
    STDG_SERVER_RESOURCES=/data/resources \
    STDG_SERVER_CONFIG_DIR=/data/config \
    STDG_HISTORY_DIR=/data/config-history \
    STDG_ADMIN_DIR=/data/admin

USER 10001:10001
WORKDIR /data
VOLUME ["/data/resources", "/data/config", "/data/config-history", "/data/admin"]
EXPOSE 3000

# The port is taken from STDG_SERVER_LISTEN, so overriding it keeps the check right.
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD ["/bin/sh", "-c", "busybox wget -q -O /dev/null http://127.0.0.1:${STDG_SERVER_LISTEN##*:}/healthz || exit 1"]

ENTRYPOINT ["stdgames-server"]
