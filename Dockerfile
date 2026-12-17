# syntax=docker/dockerfile:1.7
#   docker build --build-arg PG_MAJOR=17 -t pg_kv:17 .
ARG PG_MAJOR=18
ARG DEBIAN=trixie

# Rust and cargo-pgrx do not depend on the PostgreSQL major, so every major
# shares this stage (and its cache).
FROM debian:${DEBIAN}-slim AS toolchain
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl pkg-config libssl-dev \
      clang libclang-dev libicu-dev \
 && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
RUN cargo install cargo-pgrx --version 0.19.3 --locked

# Server headers (and, for the pgrx-test target, server binaries) for this major.
FROM toolchain AS pgdev
ARG PG_MAJOR
ARG DEBIAN
# Server headers for this major from the PostgreSQL apt repository (PGDG), the
# same packages the official postgres images are built from.
RUN install -d /usr/share/postgresql-common/pgdg \
 && curl -fsSL -o /usr/share/postgresql-common/pgdg/apt.postgresql.org.asc \
      https://www.postgresql.org/media/keys/ACCC4CF8.asc \
 && echo "deb [signed-by=/usr/share/postgresql-common/pgdg/apt.postgresql.org.asc] https://apt.postgresql.org/pub/repos/apt ${DEBIAN}-pgdg main" \
      > /etc/apt/sources.list.d/pgdg.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends postgresql-server-dev-${PG_MAJOR} \
 && rm -rf /var/lib/apt/lists/*
RUN cargo pgrx init --pg${PG_MAJOR} /usr/lib/postgresql/${PG_MAJOR}/bin/pg_config

# `#[pg_test]` tests (src/tests.rs) through `cargo pgrx test`. The image build
# fails if a test fails:
#   docker build --target pgrx-test --build-arg PG_MAJOR=17 .
# PostgreSQL refuses to run as root, so the tests run as an unprivileged user
# that may install the extension into this major's directories.
FROM pgdev AS pgrx-test
ARG PG_MAJOR
RUN apt-get update  && apt-get install -y --no-install-recommends postgresql-${PG_MAJOR}  && rm -rf /var/lib/apt/lists/*  && useradd --create-home --uid 1000 tester  && chown -R tester /usr/share/postgresql/${PG_MAJOR}/extension /usr/lib/postgresql/${PG_MAJOR}/lib
USER tester
# One test at a time: every test shares the server's single, non-transactional cache.
ENV RUST_TEST_THREADS=1
ENV USER=tester CARGO_HOME=/home/tester/.cargo CARGO_TARGET_DIR=/home/tester/target PATH=/home/tester/.cargo/bin:/usr/local/cargo/bin:$PATH
RUN cargo pgrx init --pg${PG_MAJOR} /usr/lib/postgresql/${PG_MAJOR}/bin/pg_config
WORKDIR /home/tester/src
COPY --chown=tester Cargo.toml Cargo.lock pg_kv.control ./
COPY --chown=tester src ./src
RUN --mount=type=cache,target=/home/tester/.cargo/registry,uid=1000     --mount=type=cache,target=/home/tester/target,uid=1000,id=pg_kv-test-target-${PG_MAJOR}     cargo pgrx test pg${PG_MAJOR}

FROM pgdev AS build
ARG PG_MAJOR
WORKDIR /src
COPY Cargo.toml Cargo.lock pg_kv.control ./
COPY src ./src
# Upgrade scripts (pg_kv--<from>--<to>.sql); cargo pgrx package ships them.
COPY sql ./sql
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=pg_kv-target-${PG_MAJOR} \
    cargo pgrx package \
      --pg-config /usr/lib/postgresql/${PG_MAJOR}/bin/pg_config \
      --no-default-features --features pg${PG_MAJOR} \
 && mkdir -p /out \
 && cp -r target/release/pg_kv-pg${PG_MAJOR}/* /out/

FROM postgres:${PG_MAJOR}-${DEBIAN}
LABEL org.opencontainers.image.source="https://github.com/Murat7Ay/pg_kv" \
      org.opencontainers.image.description="PostgreSQL with pg_kv: a Redis-style cache, rate limiter and sorted sets in shared memory" \
      org.opencontainers.image.licenses="PostgreSQL"
COPY --from=build /out/ /
# Preload pg_kv in every cluster this image initializes, so it still works when
# the command is overridden (Testcontainers, Kubernetes, compose files). This is
# how the official image sets listen_addresses.
RUN sed -ri "s/^#?(shared_preload_libraries)\s*=\s*'[^']*'/\1 = 'pg_kv'/" /usr/share/postgresql/postgresql.conf.sample \
 && grep -q "^shared_preload_libraries = 'pg_kv'" /usr/share/postgresql/postgresql.conf.sample
