# syntax=docker/dockerfile:1.7@sha256:a57df69d0ea827fb7266491f2813635de6f17269be881f696fbfdf2d83dda33e
#
# pgrust on Debian 13 "trixie" (glibc), the base of the official postgres:18 image.
#
#   docker build -f docker/pgrust/Dockerfile -t pgrust .
#
# Stages:
#   source   Debian + the C/C++ build dependencies + the Rust toolchain rust-toolchain.toml pins + the sources
#   train    the server with counters, run on the training corpus (benchmarks/pgo)
#   profile  what the counters say, one file; `--target profile` makes it alone, `--build-context profile=DIR` takes an
#            earlier one from DIR and skips the training
#   build    cargo build of postgres, initdb, psql and pg_isready
#   store    with SCCACHE=1 the crates that build compiled or reused; `--build-context stored=DIR` gives it an earlier store
#   client   the official postgres image, of which the runtime takes PostgreSQL's own programs
#   runtime  debian:trixie-slim with the four binaries and their share/ directory, PostgreSQL's psql, pg_dump and other
#            programs, and the official postgres image's entrypoint
#
# Build args:
#   RUST_VERSION    must match rust-toolchain.toml
#   CARGO_PROFILE   release (default) | fast-profile (no LTO, faster to build) | dist (fat LTO)
#                   | profiling (release with symbols and line tables)
#   PGO             1: the server is built with the profile of the stage `profile`
#   SCCACHE         1: crates compiled before, from unchanged sources, come from the store; never for a published image
#   FEATURES        cargo features beyond the default ones, for a test image (main_main/refuse-nth)
#   PGRUST_BUILD_ID short commit stamped into version(); .git is not in the build context
#
# Native builds only: the image is built on a runner of its own architecture.

ARG DEBIAN_IMAGE=debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
ARG POSTGRES_IMAGE=postgres:18.7-trixie@sha256:5bf055c7e002b432aea71501b03b09c53097f68e4456a87529efb48637fae579
ARG PGO=0

FROM ${DEBIAN_IMAGE} AS source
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
WORKDIR /src
COPY . .

FROM source AS train
# pgbench and a full psql for the training run (its server is ours); gawk: mawk takes minutes for the corpus's overlap check.
RUN set -eux; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends postgresql-17 gawk; \
    rm -rf /var/lib/apt/lists/*; \
    rustup component add llvm-tools
# The counters are placed before link-time optimization, which this build leaves out: it doubles its time. By RUSTFLAGS, not by
# another cargo profile: cargo hashes the profile into every symbol's name, and a profile is matched by name.
RUN --mount=type=cache,id=pgrust-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=pgrust-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=pgrust-target,target=/src/target \
    set -eux; \
    mkdir -p /pgo/build /pgo/raw /pgo/corpus /pgo/bin; \
    LLVM_PROFILE_FILE=/pgo/build/%p-%m.profraw CARGO_TARGET_DIR=target/pgo \
        RUSTFLAGS="-Cprofile-generate=/pgo/raw -Clinker-plugin-lto=no -Clto=off" \
        cargo build --locked --profile dist -p main_main -p initdb -p pg_isready; \
    rm -rf /pgo/build; \
    PGRUST_PGO_FIXTURE_EVENTS=1000000 PGRUST_PGO_FIXTURE_TENANTS=4000 benchmarks/pgo/gen-corpus.sh /pgo/corpus; \
    cp -r target/pgo/dist/share /pgo/bin/; \
    for b in postgres initdb pg_isready; do cp "target/pgo/dist/$b" /pgo/bin/; done; \
    chown -R postgres /pgo; \
    setpriv --reuid=postgres --regid=postgres --init-groups env HOME=/pgo LLVM_PROFILE_FILE=/pgo/raw/%p-%m.profraw \
        PATH=/usr/lib/postgresql/17/bin:/usr/bin:/bin docker/pgrust/pgo-train.sh /pgo/bin /pgo/corpus; \
    "$(rustc --print sysroot)"/lib/rustlib/*/bin/llvm-profdata merge -o /pgo/merged.profdata /pgo/raw

FROM scratch AS profile-0
FROM scratch AS profile-1
COPY --from=train /pgo/merged.profdata /
FROM profile-${PGO} AS profile

FROM scratch AS stored

FROM source AS build
ARG CARGO_PROFILE=release
ARG PGO=0
ARG SCCACHE=0
ARG FEATURES=""
ARG PGRUST_BUILD_ID=""
ENV PGRUST_BUILD_ID=${PGRUST_BUILD_ID}
# With the profile every cargo profile is built as `dist`, whose symbols it names, its own settings by RUSTFLAGS.
# Thin link-time optimization in place of fat goes to the server's last step alone: rustc refuses that option for a library.
# sccache takes and keeps libraries alone, under a hash of their sources, dependencies and options. A hit renews its file's
# time, so what is older than this build was not used by it and leaves the store. Without the program all is compiled.
RUN --mount=type=cache,id=pgrust-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=pgrust-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=pgrust-target,target=/src/target \
    --mount=from=profile,target=/profile \
    --mount=from=stored,target=/stored \
    set -eux; \
    mkdir /store; \
    if [ "${SCCACHE}" = 1 ]; then \
        v="sccache-v0.23.0-$(uname -m)-unknown-linux-musl"; \
        case "$(uname -m)" in \
            x86_64) sum=14a7dbbc66390341a5107c442d01e2c79b384d9730eaa5e480c7fbb75133fecb ;; \
            aarch64) sum=1fbb6f1e11cd2ffff123b448c45d4b436f79f308a7134a9f1bfb3f1138109007 ;; \
        esac; \
        if curl --proto '=https' --tlsv1.2 --max-time 60 -sSfL -o /tmp/sccache.tar.gz \
                "https://github.com/mozilla/sccache/releases/download/v0.23.0/$v.tar.gz" \
            && echo "$sum  /tmp/sccache.tar.gz" | sha256sum -c -; then \
            tar -xzf /tmp/sccache.tar.gz -C /usr/local/bin --strip-components=1 "$v/sccache"; \
            cp -a /stored/. /store/; touch /tmp/started; \
            export RUSTC_WRAPPER=sccache SCCACHE_DIR=/store SCCACHE_DIRECT=false SCCACHE_IGNORE_SERVER_IO_ERROR=1; \
        fi; \
    fi; \
    p="${CARGO_PROFILE}"; server="-p main_main"; \
    if [ "${PGO}" = 1 ]; then \
        case "$p" in \
            dist) f="" ;; \
            release) f=""; server="" ;; \
            profiling) f="-Cdebuginfo=1 -Cstrip=none"; server="" ;; \
            fast-profile) f="-Clinker-plugin-lto=no -Clto=off -Ccodegen-units=16 -Cstrip=none" ;; \
            *) echo "no trained build of the cargo profile $p"; exit 1 ;; \
        esac; \
        p=dist; export RUSTFLAGS="-Cprofile-use=/profile/merged.profdata $f"; \
    fi; \
    if [ -z "$server" ]; then \
        cargo rustc --locked --profile "$p" ${FEATURES:+--features "${FEATURES}"} -p main_main --bin postgres -- -Clto=thin; \
        FEATURES=""; \
    fi; \
    cargo build --locked --profile "$p" ${FEATURES:+--features "${FEATURES}"} $server -p initdb -p psql -p pg_isready; \
    if [ -n "${RUSTC_WRAPPER:-}" ]; then \
        sccache --show-stats; sccache --stop-server > /dev/null || true; \
        find /store -type f ! -newer /tmp/started -delete; du -sh /store; \
    fi; \
    mkdir -p /out/bin; \
    cp "target/$p/postgres" "target/$p/initdb" "target/$p/psql" \
        "target/$p/pg_isready" /out/bin/; \
    cp -a "target/$p/share" /out/bin/share; \
    /out/bin/postgres --version; ldd /out/bin/postgres

FROM scratch AS store
COPY --from=build /store /

# PostgreSQL's own programs, as people and scripts call them inside the container: all of the client package but pg_config
# and pg_combinebackup, and of the server's those that work on a cluster at rest or start one.
FROM ${POSTGRES_IMAGE} AS client
RUN set -eux; \
    mkdir -p /out/bin /out/lib; \
    cd /usr/lib/postgresql/18/bin; \
    cp clusterdb createdb createuser dropdb dropuser pg_amcheck pg_basebackup pg_dump pg_dumpall pg_isready pg_receivewal \
        pg_recvlogical pg_restore pg_verifybackup psql reindexdb vacuumdb \
        pg_archivecleanup pg_checksums pg_controldata pg_ctl pg_resetwal pg_waldump pgbench vacuumlo /out/bin/; \
    cp /usr/share/doc/postgresql-client-18/copyright /out/bin/COPYRIGHT; \
    cp -L /usr/lib/*/libpq.so.5 /out/lib/

FROM ${DEBIAN_IMAGE} AS runtime
# libxml2 and libicu76: the server loads both at run time, for the xml type and the ICU collations.
# libreadline8t64 to libssl3t64: what PostgreSQL's programs are linked to. libnss-wrapper, xz-utils, zstd: the entrypoint's.
# uid and gid 999: the official postgres image's, so a data volume moves between the two.
RUN set -eux; \
    groupadd -r -g 999 postgres; \
    useradd -r -u 999 -g postgres -d /var/lib/postgresql -s /bin/bash postgres; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends libre2-11 libstdc++6 libxml2 libicu76 tzdata gosu locales \
        libreadline8t64 libldap2 liblz4-1 libxxhash0 libzstd1 zlib1g libgssapi-krb5-2 libssl3t64 \
        libnss-wrapper xz-utils zstd; \
    localedef -i en_US -c -f UTF-8 -A /usr/share/locale/locale.alias en_US.UTF-8; \
    rm -rf /var/lib/apt/lists/*; \
    mkdir -p /var/lib/postgresql/data /var/run/postgresql /docker-entrypoint-initdb.d; \
    chown -R postgres:postgres /var/lib/postgresql /var/run/postgresql; \
    chmod 1777 /var/lib/postgresql /var/lib/postgresql/data; \
    chmod 3777 /var/run/postgresql
COPY --from=build /out/bin /usr/local/pgrust/bin
COPY --chmod=0755 docker/pgrust/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
COPY --from=client /out/bin /usr/lib/postgresql/18/bin
COPY --from=client /out/lib /usr/local/lib
# pg_ctl starts the `postgres` beside it only when that answers -V with pg_ctl's own version, Debian's suffix included.
RUN ldconfig; \
    set -eux; \
    cd /usr/lib/postgresql/18/bin; \
    printf '#!/bin/sh\n[ "$*" != -V ] || exec echo "%s"\nexec /usr/local/pgrust/bin/postgres "$@"\n' \
        "postgres$(pg_ctl=$(./pg_ctl --version); echo "${pg_ctl#pg_ctl}")" > postgres; \
    chmod 755 postgres; \
    ln -s /usr/local/pgrust/bin/postgres /usr/local/pgrust/bin/initdb /usr/local/bin/; \
    ln -s /usr/local/pgrust/bin/initdb .; \
    for b in *; do \
        if [ -x "$b" ] && "./$b" --version && [ ! -e "/usr/local/bin/$b" ]; then ln -s "$PWD/$b" /usr/local/bin/; fi; \
    done; \
    ./pg_ctl --version; /usr/local/bin/postgres --version; \
    ls /usr/lib/*/libicui18n.so.* /usr/lib/*/libxml2.so.*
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
# PGHOST: the server's own connections (dblink, postgres_fdw) default to /tmp.
# LANG: the official image's; initdb makes the cluster's databases in it, so text sorts the same in the two images.
ENV PG_MAJOR=18 \
    PGDATA=/var/lib/postgresql/data \
    PGHOST=/var/run/postgresql \
    RUST_MIN_STACK=33554432 \
    LANG=en_US.utf8

# As in every release: a container made anew by `docker compose up` takes a volume without a name along only where the new
# image declares the same path. One mounted at /var/lib/postgresql: the entrypoint's `pgrust_data_folder`.
VOLUME /var/lib/postgresql/data
STOPSIGNAL SIGINT
EXPOSE 5432
# The entrypoint marks the server that runs the init scripts. A Docker before 25 has no start interval and checks first after a minute.
HEALTHCHECK --interval=60s --timeout=5s --start-period=60s --start-interval=2s --retries=3 \
    CMD psql -U "${POSTGRES_USER:-postgres}" -d postgres -Atqc "select current_setting('docker_entrypoint.initializing', true) is null" | grep -qx t
ENTRYPOINT ["docker-entrypoint.sh"]
CMD ["postgres"]
