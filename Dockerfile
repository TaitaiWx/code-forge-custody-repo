ARG RUST_REGISTRY_BASE=rust-empty-cache
ARG PNPM_STORE_BASE=web-empty-store

FROM ubuntu:24.04 AS rust-runtime-base
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git libssl3t64 postgresql-client-16 tini && \
    rm -rf /var/lib/apt/lists/* && \
    groupadd --gid 10001 forged && \
    useradd --uid 10001 --gid forged --home-dir /data --no-create-home --shell /usr/sbin/nologin forged && \
    install -d -m 0750 -o forged -g forged /data /data/repos
USER forged
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080 2222
ENV HOME=/data \
    MALLOC_ARENA_MAX=4 \
    MALLOC_MMAP_THRESHOLD_=1048576 \
    FORGED_DATA_DIR=/data \
    FORGED_HTTP_ADDR=:8080 \
    FORGED_SSH_ADDR=:2222 \
    FORGED_CI_REQUIRE_EXTERNAL_RUNNER=true \
    FORGED_BACKUP_SCHEDULE_HOURS=24 \
    FORGED_BACKUP_RETAIN=7
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/forged"]
CMD ["serve", "--migrate"]

FROM node:24-alpine@sha256:c20202e30389495313c0525dea9595a486ff2b09dda6bdf40bf95706e2498a54 AS web-toolchain
WORKDIR /web
RUN npm install --global pnpm@11.23.0
RUN apk add --no-cache curl git

FROM web-toolchain AS web-empty-store
RUN mkdir -p /root/.local/share/pnpm/store /root/.cache/pnpm

FROM ${PNPM_STORE_BASE} AS web-store-cache

FROM web-toolchain AS web-ci
COPY --from=web-store-cache /root/.local/share/pnpm/store/ /opt/forge-pnpm/store/
COPY --from=web-store-cache /root/.cache/pnpm/ /opt/forge-pnpm/metadata/
RUN chmod -R a+rX /opt/forge-pnpm

FROM python:3.13-alpine@sha256:b47659d21a60135f52f162f9a9234784dcef99bdbaf6cd57c8486bfd0eddb29d AS python-ci
RUN python -m compileall -q -j 2 /usr/local/lib/python3.13

FROM rust:1.94.1-bookworm@sha256:6ae102bdbf528294bc79ad6e1fae682f6f7c2a6e6621506ba959f9685b308a55 AS rust-toolchain
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends \
      cmake libclang-dev libssl-dev pkg-config && \
    rm -rf /var/lib/apt/lists/*

FROM rust-toolchain AS rust-empty-cache
RUN mkdir -p /usr/local/cargo/registry/cache /usr/local/cargo/registry/index

FROM ${RUST_REGISTRY_BASE} AS rust-registry-cache

FROM rust-registry-cache AS rust-dependency-cache
RUN set -eu; cd /src; \
    if [ -d backend/target/release ]; then \
      cd backend; \
      set --; \
      for manifest in apps/*/Cargo.toml crates/*/Cargo.toml; do \
        package="${manifest%/Cargo.toml}"; set -- "$@" -p "${package##*/}"; \
      done; \
      cargo clean --offline "$@" && cargo clean --offline --release "$@"; \
    else mkdir -p backend/target/release; fi; \
    mkdir -p /src/backend/target/debug

FROM rust-toolchain AS rust-ci-base
COPY --from=rust-dependency-cache /src/backend/target/debug/ /opt/forge-target/debug/
COPY --from=rust-dependency-cache /src/backend/target/release/ /opt/forge-target/release/
COPY --from=rust-registry-cache /usr/local/cargo/registry/cache/ /usr/local/cargo/registry/cache/
COPY --from=rust-registry-cache /usr/local/cargo/registry/index/ /usr/local/cargo/registry/index/
RUN rm -rf /opt/forge-target/debug/incremental /opt/forge-target/release/incremental && \
    chmod 1777 "$CARGO_HOME" && chmod -R a+rwX "$CARGO_HOME/registry"
USER 10001:10001
RUN test -z "$(find /opt/forge-target ! -readable -print -quit)"
USER root

FROM rust-ci-base AS rust-ci
ARG RUNNER_UID=10001
ARG RUNNER_GID=10001
RUN set -eu; test "$RUNNER_UID" -gt 0; test "$RUNNER_GID" -gt 0; \
    getent group "$RUNNER_GID" >/dev/null || groupadd --gid "$RUNNER_GID" forge-build; \
    useradd --no-create-home --no-log-init --home-dir /tmp --shell /usr/sbin/nologin \
      --uid "$RUNNER_UID" --gid "$RUNNER_GID" forge-build
USER forge-build
RUN test "$(id -u)" = "$RUNNER_UID" && test "$(id -g)" = "$RUNNER_GID" && \
    test "$(id -un)" = forge-build && command -v ssh-keygen

FROM web-toolchain AS web
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY web/ ./
RUN pnpm build

FROM rust-ci-base AS rust-backend
COPY backend/ ./backend/
COPY resources/api/ ./resources/api/
COPY resources/systemd/ ./resources/systemd/
ARG VERSION=docker
ARG CARGO_BUILD_JOBS=2
RUN target="$(rustc -vV | awk '$1 == "host:" { print $2 }')" && \
    if cargo fetch --locked --offline --target "$target" --manifest-path backend/Cargo.toml >/dev/null 2>&1; then \
      export CARGO_NET_OFFLINE=true; \
    fi && \
    mkdir -p backend/target && cp -a /opt/forge-target/release backend/target/ && \
    FORGED_VERSION="${VERSION}" CARGO_PROFILE_RELEASE_STRIP=symbols \
      cargo build --locked --release --workspace --jobs "${CARGO_BUILD_JOBS}" --manifest-path backend/Cargo.toml && \
    install -d /out && \
    install -m 0755 backend/target/release/forged backend/target/release/forged-runner backend/target/release/forged-agent backend/target/release/forge /out/

FROM rust-backend AS rust-ci-seed
RUN CARGO_PROFILE_DEV_DEBUG=0 cargo check --locked --workspace --tests --jobs "${CARGO_BUILD_JOBS}" --manifest-path backend/Cargo.toml && \
    CARGO_PROFILE_RELEASE_STRIP=symbols cargo test --locked --release --no-run -p forged-agent --jobs "${CARGO_BUILD_JOBS}" --manifest-path backend/Cargo.toml

FROM scratch AS web-assets
COPY --from=web /web/dist/ /

FROM rust-runtime-base AS rust-api
COPY --from=rust-backend /out/ /usr/local/bin/

FROM rust-api AS rust-runtime
ENV FORGED_WEB_DIR=/usr/local/share/forged/web
COPY --from=web /web/dist/ /usr/local/share/forged/web/
