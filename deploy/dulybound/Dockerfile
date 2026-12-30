# syntax=docker/dockerfile:1
# dulybound (the site and the identity provider; later also the manager) →
# dulybound.org and users.dulybound.org. One binary: the templates, db.css and the sample content are
# embedded at build time, so the runtime image carries nothing else.
#
# cargo-chef layering caches the dependency compile (keyed on Cargo.lock), the
# same pattern as mingo's deploy/mingo/Dockerfile. Meant to be built in CI and
# deployed by IMAGE (`dokku git:from-image`); the host never compiles. Build
# context = repo root.
#
# Base pinned to a specific toolchain by digest (the tag names the rustc the
# digest carries); the release-candidate rc / rust job requires
# tag = image RUST_VERSION = CI rustc. Bump deliberately on Rust upgrades.
FROM rust:1.93.1-bookworm@sha256:7c4ae649a84014c467d79319bbf17ce2632ae8b8be123ac2fb2ea5be46823f31 AS chef
RUN cargo install cargo-chef --version 0.1.78 --locked
WORKDIR /src

# Only what cargo reads. A change to docs or deploy files leaves every Rust
# layer cached; a change to a template re-runs only the final build step.
FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY dulybound/Cargo.toml dulybound/build.rs dulybound/
COPY dulybound/src dulybound/src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=planner /src/recipe.json recipe.json
# Deps cook into an IMAGE LAYER (no target cache mount): `--mount=type=cache`
# contents persist in neither dokku nor GitHub's type=gha layer cache. Keyed
# only on recipe.json → re-cooks only when the dependency graph changes.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    cargo chef cook --release -p dulybound --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY dulybound dulybound
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    cargo build --release --locked -p dulybound \
    && cp target/release/dulybound /dulybound

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data
COPY --from=build /dulybound /usr/local/bin/dulybound
WORKDIR /app
# Dokku reads its health check from here.
COPY deploy/dulybound/app.json app.json
# /data is where the dokku storage mount goes: the database, and the
# identity provider's and the manager's keys unless DULYBOUND_IDP_SECRET and
# DULYBOUND_MANAGER_SECRET supply them.
ENV DULYBOUND_BIND=0.0.0.0:5000 \
    DULYBOUND_DB=/data/dulybound.sqlite \
    DULYBOUND_IDP_KEY_FILE=/data/idp-key.json \
    DULYBOUND_MANAGER_KEY_FILE=/data/manager-key.json
EXPOSE 5000
CMD ["dulybound"]
