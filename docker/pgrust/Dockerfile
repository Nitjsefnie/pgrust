# syntax=docker/dockerfile:1.7@sha256:a57df69d0ea827fb7266491f2813635de6f17269be881f696fbfdf2d83dda33e
#
# pgrust on Debian 13 "trixie" (glibc), the base of the official postgres:18 image.
#
#   docker build -f docker/pgrust/Dockerfile -t pgrust .
#
# Stages:
#   build    Debian + the C/C++ build dependencies + the Rust toolchain rust-toolchain.toml pins,
#            then cargo build of postgres, initdb, psql and pg_isready
#   runtime  debian:trixie-slim with the four binaries, their share/ directory and an entrypoint
#            that honours the official postgres image's main environment variables
#
# Build args:
#   RUST_VERSION    must match rust-toolchain.toml
#   CARGO_PROFILE   release (default) | fast-profile (no LTO, faster to build) | dist (fat LTO)
#                   | profiling (release with symbols and line tables)
#   PGO             1: the server is built twice, first with counters, to run the training corpus (benchmarks/pgo) on it, then
#                   with what they say
#   FEATURES        cargo features beyond the default ones, for a test image (main_main/refuse-nth)
#   PGRUST_BUILD_ID short commit stamped into version(); .git is not in the build context
#
# Native builds only: the image is built on a runner of its own architecture.

ARG DEBIAN_IMAGE=debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

FROM ${DEBIAN_IMAGE} AS build
ARG RUST_VERSION=1.96.0
# perl + make: vendored OpenSSL's Configure. libre2-dev pulls libabsl-dev; pkg-config resolves both.
RUN set -eux; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential perl pkg-config ca-certificates curl libre2-dev libabsl-dev; \
    rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    CARGO_TERM_COLOR=never
RUN set -eux; \
    case "$(uname -m)" in \
        x86_64) sum=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13 ;; \
        aarch64) sum=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125 ;; \
    esac; \
    curl --proto '=https' --tlsv1.2 -sSf -o /tmp/rustup-init \
        "https://static.rust-lang.org/rustup/archive/1.29.4/$(uname -m)-unknown-linux-gnu/rustup-init"; \
    echo "$sum  /tmp/rustup-init" | sha256sum -c -; \
    chmod +x /tmp/rustup-init; \
    /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain "${RUST_VERSION}"; \
    rm /tmp/rustup-init; \
    rustc --version; cargo --version
ARG CARGO_PROFILE=release
ARG PGO=0
ARG FEATURES=""
# pgbench and a full psql for the training run (its server is ours); gawk: mawk takes minutes for the corpus's overlap check.
RUN set -eux; [ "${PGO}" = 1 ] || exit 0; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends postgresql-17 gawk; \
    rm -rf /var/lib/apt/lists/*; \
    rustup component add llvm-tools
ARG PGRUST_BUILD_ID=""
ENV PGRUST_BUILD_ID=${PGRUST_BUILD_ID}
WORKDIR /src
COPY . .
RUN --mount=type=cache,id=pgrust-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=pgrust-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=pgrust-target,target=/src/target \
    set -eux; \
    if [ "${PGO}" = 1 ]; then \
        mkdir -p /pgo/build /pgo/raw /pgo/corpus; \
        LLVM_PROFILE_FILE=/pgo/build/%p-%m.profraw RUSTFLAGS="-Cprofile-generate=/pgo/raw" CARGO_TARGET_DIR=target/pgo \
            cargo build --locked --profile "${CARGO_PROFILE}" -p main_main -p initdb -p pg_isready; \
        rm -rf /pgo/build; \
        PGRUST_PGO_FIXTURE_EVENTS=1000000 PGRUST_PGO_FIXTURE_TENANTS=4000 benchmarks/pgo/gen-corpus.sh /pgo/corpus; \
        cp -r "target/pgo/${CARGO_PROFILE}/share" /pgo/share; \
        mkdir /pgo/bin; mv /pgo/share /pgo/bin/; \
        for b in postgres initdb pg_isready; do cp "target/pgo/${CARGO_PROFILE}/$b" /pgo/bin/; done; \
        chown -R postgres /pgo; \
        setpriv --reuid=postgres --regid=postgres --init-groups env HOME=/pgo LLVM_PROFILE_FILE=/pgo/raw/%p-%m.profraw \
            PATH=/usr/lib/postgresql/17/bin:/usr/bin:/bin docker/pgrust/pgo-train.sh /pgo/bin /pgo/corpus; \
        ls -la /pgo/raw | head; \
        "$(rustc --print sysroot)"/lib/rustlib/*/bin/llvm-profdata merge -o /pgo/merged.profdata /pgo/raw; \
        export RUSTFLAGS="-Cprofile-use=/pgo/merged.profdata"; \
    fi; \
    cargo build --locked --profile "${CARGO_PROFILE}" ${FEATURES:+--features "${FEATURES}"} -p main_main -p initdb -p psql -p pg_isready; \
    mkdir -p /out/bin; \
    cp "target/${CARGO_PROFILE}/postgres" "target/${CARGO_PROFILE}/initdb" "target/${CARGO_PROFILE}/psql" \
        "target/${CARGO_PROFILE}/pg_isready" /out/bin/; \
    cp -a "target/${CARGO_PROFILE}/share" /out/bin/share; \
    /out/bin/postgres --version; ldd /out/bin/postgres

FROM ${DEBIAN_IMAGE} AS runtime
# libxml2, and the ICU it brings: the server loads both at run time, for the xml type and the ICU collations.
# uid and gid 999: the official postgres image's, so a data volume moves between the two.
RUN set -eux; \
    groupadd -r -g 999 postgres; \
    useradd -r -u 999 -g postgres -d /var/lib/postgresql -s /bin/bash postgres; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends libre2-11 libstdc++6 libxml2 tzdata gosu locales; \
    localedef -i en_US -c -f UTF-8 -A /usr/share/locale/locale.alias en_US.UTF-8; \
    rm -rf /var/lib/apt/lists/*; \
    mkdir -p /var/lib/postgresql/data /var/run/postgresql /docker-entrypoint-initdb.d; \
    chown -R postgres:postgres /var/lib/postgresql /var/run/postgresql; \
    chmod 3777 /var/run/postgresql
COPY --from=build /out/bin /usr/local/pgrust/bin
COPY --chmod=0755 docker/pgrust/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
RUN for b in postgres initdb psql pg_isready; do ln -s /usr/local/pgrust/bin/$b /usr/local/bin/$b; done \
 && /usr/local/bin/postgres --version
# random_page_cost, cpu_index_tuple_cost: the server's defaults are a spinning disk's page and a row that costs the same however
# it is read. On an SSD or a cached database a page costs little more in random order, while a row fetched through an index
# takes this engine about five times the work of a row of a table scan: a few files' rows come through the index, whole tables
# do not.
# hash_mem_multiplier: a hash table past its share of memory costs this engine two copies and a file for every row of both
# sides, about 1,000 instructions a row; at 5 instead of 2 a join of a few million rows under work_mem = 64MB stays in memory.
# listen_addresses: every address, as in the official image; not on the command line, where it would outrank the configuration.
# A cluster takes all four at initdb, in its postgresql.conf.
RUN sed -i -e "s/^#listen_addresses = 'localhost'/listen_addresses = '*'         /" -e 's/^#random_page_cost = 4\.0/random_page_cost = 1.1 /' -e 's/^#cpu_index_tuple_cost = 0\.005/cpu_index_tuple_cost = 0.03  /' -e 's/^#hash_mem_multiplier = 2\.0/hash_mem_multiplier = 5.0 /' /usr/local/pgrust/bin/share/postgresql.conf.sample \
 && grep -q "^listen_addresses = '\*'" /usr/local/pgrust/bin/share/postgresql.conf.sample \
 && grep -q '^random_page_cost = 1\.1' /usr/local/pgrust/bin/share/postgresql.conf.sample \
 && grep -q '^cpu_index_tuple_cost = 0\.03' /usr/local/pgrust/bin/share/postgresql.conf.sample \
 && grep -q '^hash_mem_multiplier = 5\.0' /usr/local/pgrust/bin/share/postgresql.conf.sample \
 && printf '\n# The start-up read of every system catalog into shared buffers (about 20 MiB on a small server); off, the first\n# statements read the pages they need.\npgrust.gravity_prewarm = off\n' >> /usr/local/pgrust/bin/share/postgresql.conf.sample

# RUST_MIN_STACK: the deep-recursion headroom the README asks for on threads; the entrypoint raises
# the main thread's stack up to the container's hard RLIMIT_STACK.
# PGHOST: pgrust's psql and pg_isready default to /tmp, the official image's clients to /var/run/postgresql.
# LANG: the official image's; initdb makes the cluster's databases in it, so text sorts the same in the two images.
ENV PGDATA=/var/lib/postgresql/data \
    PGHOST=/var/run/postgresql \
    RUST_MIN_STACK=33554432 \
    LANG=en_US.utf8

VOLUME /var/lib/postgresql/data
STOPSIGNAL SIGINT
EXPOSE 5432
HEALTHCHECK --interval=10s --timeout=5s --start-period=60s --retries=6 \
    CMD psql -U "${POSTGRES_USER:-postgres}" -d postgres -Atqc 'select 1' || exit 1
ENTRYPOINT ["docker-entrypoint.sh"]
CMD ["postgres"]
