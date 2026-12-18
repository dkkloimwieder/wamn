# WAMN images
#   cargo xtask build-platform --registry <registry> --out <chart directory>
# For the edge device binary, use --target edge with a checkout cache key.
# `cargo xtask build-platform` builds host, control, identity and edge-web.
# It pins host in the app chart and control in the org chart.
# It pins control, identity, and edge-web in the platform chart.
# BuildKit locks the shared registry and Git caches and each checkout's target cache.
# The build-native stage compiles host, control, identity, the CDC reader, and the credential helper together.
# The host executable links no provisioning or replication credential code.
ARG DUCKDB_IMAGE
FROM ${DUCKDB_IMAGE} AS duckdb

FROM rust:1.100.1-trixie AS toolchain
# libprotobuf-dev carries the well-known types (google/protobuf/*.proto)
# that protobuf-compiler alone does not ship on Debian.
RUN apt-get update && apt-get install -y --no-install-recommends clang mold protobuf-compiler libprotobuf-dev git && rm -rf /var/lib/apt/lists/*
WORKDIR /build

# Every native build stage uses the same source stage.
FROM toolchain AS root-source
COPY Cargo.toml Cargo.lock ./
COPY mise.toml ./
COPY crates ./crates
COPY wit ./wit
# Both workspaces consume guest libraries and binding sources.
COPY packages ./packages
COPY services ./services
COPY test-support ./test-support
COPY tests ./tests
# xtask is a workspace member, so Cargo needs
# its manifest to load the workspace.
COPY xtask ./xtask
# The copied .cargo/config.toml selects clang and mold and limits build jobs.
COPY .cargo/config.toml ./.cargo/config.toml
COPY deploy ./deploy
# rust-toolchain.toml is deliberately absent: the base image already ships the
# pinned Rust line, and copying it would force a rustup download in the image.

# The target cache is keyed by checkout, so a bump from one checkout reuses
# its compiled dependencies and no other checkout overwrites them.
FROM root-source AS build-native
ARG WAMN_CHECKOUT_KEY
RUN --mount=type=cache,id=wamn-root-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=wamn-root-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=wamn-root-target-native-${WAMN_CHECKOUT_KEY},target=/build/target,sharing=locked \
    test -n "$WAMN_CHECKOUT_KEY" \
 && cargo build --locked --release -p wamn-host -p wamn-control -p wamn-oci -p wamn-cdc-reader -p wamn-identity-service \
 && install -D -m 0755 target/release/wamn-host /native-output/wamn-host \
 && install -D -m 0755 target/release/wamn-control /native-output/wamn-control \
 && install -D -m 0755 target/release/docker-credential-wamn /native-output/docker-credential-wamn \
 && install -D -m 0755 target/release/wamn-cdc-reader /native-output/wamn-cdc-reader \
 && install -D -m 0755 target/release/wamn-identity /native-output/wamn-identity

# ---- Cross-compiled aarch64 binary for the edge device ----------------------
# The Debian cross compiler builds C code in aws-lc-sys and libsqlite3-sys.
# Rust also uses it as the linker.
FROM root-source AS build-edge
ARG WAMN_CHECKOUT_KEY
RUN apt-get update && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross && rm -rf /var/lib/apt/lists/* \
 && rustup target add aarch64-unknown-linux-gnu
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
RUN --mount=type=cache,id=wamn-root-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=wamn-root-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=wamn-root-target-edge-${WAMN_CHECKOUT_KEY},target=/build/target,sharing=locked \
    test -n "$WAMN_CHECKOUT_KEY" \
 && cargo build --locked --release -p wamn-edge --target aarch64-unknown-linux-gnu \
 && mkdir -p /native-output \
 && aarch64-linux-gnu-strip -o /native-output/wamn-edge target/aarch64-unknown-linux-gnu/release/wamn-edge

# ---- Cluster web service for linux/amd64 ------------------------------------
FROM root-source AS build-edge-web
ARG WAMN_CHECKOUT_KEY
RUN --mount=type=cache,id=wamn-root-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=wamn-root-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=wamn-root-target-native-${WAMN_CHECKOUT_KEY},target=/build/target,sharing=locked \
    test -n "$WAMN_CHECKOUT_KEY" \
 && cargo build --locked --release -p wamn-web \
 && install -D -m 0755 target/release/wamn-web /native-output/wamn-web

FROM debian:trixie-slim AS edge-web
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build-edge-web /native-output/wamn-web /usr/local/bin/wamn-web
ENV HOME=/tmp
# Retry a lost DNS reply after one second. Try full names before adding search suffixes.
ENV RES_OPTIONS="ndots:1 timeout:1 attempts:5"
ENTRYPOINT ["/usr/local/bin/wamn-web"]

# ---- combined HTTP and durable-queue host image ----------------------------
FROM debian:trixie-slim AS host
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build-native /native-output/wamn-host /usr/local/bin/wamn-host
COPY --from=build-native /native-output/wamn-cdc-reader /usr/local/bin/wamn-cdc-reader
# wash-runtime runs this helper for a registry listed under credHelpers in config.json.
COPY --from=build-native /native-output/docker-credential-wamn /usr/local/bin/docker-credential-wamn
ENV HOME=/tmp
# Retry a lost DNS reply after one second. Try full names before adding search suffixes.
ENV RES_OPTIONS="ndots:1 timeout:1 attempts:5"
ENTRYPOINT ["/usr/local/bin/wamn-host"]

# Workers use the prepared charts included in the selected image.
FROM root-source AS control-deploy

# ---- Base image for the control service -------------------------------------
FROM debian:trixie-slim AS control-base
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
ARG HELM_URL
ARG HELM_CHECKSUM
ADD --checksum=${HELM_CHECKSUM} ${HELM_URL} /tmp/helm.tgz
RUN tar -xzf /tmp/helm.tgz -C /usr/local/bin --strip-components=1 linux-amd64/helm \
 && rm /tmp/helm.tgz
COPY --from=build-native /native-output/docker-credential-wamn /usr/local/bin/docker-credential-wamn
COPY --from=control-deploy /build/deploy /usr/local/share/wamn/deploy
ENV HOME=/tmp
# Retry a lost DNS reply after one second. Try full names before adding search suffixes.
ENV RES_OPTIONS="ndots:1 timeout:1 attempts:5"

# ---- native org control service and its operation worker -----------------
FROM control-base AS control
COPY --from=duckdb /duckdb /usr/local/bin/duckdb
COPY deploy/charts/logs/files/retention /etc/wamn/log_retention
COPY services/control/log_read.sql /etc/wamn/log_read.sql
COPY --from=build-native /native-output/wamn-control /usr/local/bin/wamn-control
ENTRYPOINT ["/usr/local/bin/wamn-control"]

# ---- identity image: separate signing authority and public JWKS ------------
FROM debian:trixie-slim AS identity
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build-native /native-output/wamn-identity /usr/local/bin/wamn-identity
ENV HOME=/tmp
# Retry a lost DNS reply after one second. Try full names before adding search suffixes.
ENV RES_OPTIONS="ndots:1 timeout:1 attempts:5"
ENTRYPOINT ["/usr/local/bin/wamn-identity"]

# ---- Stripped aarch64 binary for the edge device ----------------------------
# Export the binary with --output.
FROM scratch AS edge
COPY --from=build-edge /native-output/wamn-edge /wamn-edge
