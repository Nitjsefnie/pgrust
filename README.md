<h1 align="center">pgrust</h1>

<p align="center">
  <strong>PostgreSQL 18, rewritten in Rust</strong>
</p>

<p align="center">
  <img alt="Postgres 18.7" src="https://img.shields.io/badge/Postgres-18.7-336791">
  <img alt="Version: v0.4-beta-fork.44" src="https://img.shields.io/badge/version-v0.4--beta--fork.44-blue">
  <a href="LICENSE"><img alt="License: AGPL-3.0" src="https://img.shields.io/badge/license-AGPL--3.0-blue"></a>
</p>

**Your PostgreSQL, doing the same work with far fewer instructions.** Same SQL, same wire protocol, same `psql`, same drivers
and ORMs. Underneath, a new engine: queries are compiled to machine code, connections are threads instead of processes, and
one budget rules all memory.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/instructions/summary-dark.svg">
  <img alt="The 22 queries together: 258 billion instructions on PostgreSQL 18.7, 101 on upstream's v0.4-beta, 70 here" src="benchmarks/instructions/summary-light.svg" width="100%">
</picture>

## Switch, and switch back

```diff
 services:
   db:
-    image: postgres:18
+    image: ghcr.io/nitjsefnie/pgrust:latest
     environment:
       POSTGRES_PASSWORD: secret
+      PGDATA: /var/lib/postgresql/18/docker
     volumes:
       - data:/var/lib/postgresql
```

That is the whole change. The server opens the data the official PostgreSQL 18 image wrote, no dump and no conversion, and the
official image can open it again afterwards. Do not leave out `PGDATA`: it is where that image keeps its data, and without it
you get an empty database beside it. Stop one server before you start the other.

Or start from nothing:

```bash
docker run -d --name pgrust -e POSTGRES_PASSWORD=secret -p 5432:5432 ghcr.io/nitjsefnie/pgrust:latest
psql -h localhost -U postgres
```

Environment variables and `/docker-entrypoint-initdb.d` scripts are the official image's; a new database lies in
`/var/lib/postgresql/data`. The image is built from this repository for linux/amd64. `latest` is the newest release, and every release has its own tag,
`v0.4-beta-fork.N`. **It is a beta:** try it on a copy of your data, and keep backups.

## What is in it

- **A compiling query engine.** Gravity turns a plan into machine code and keeps it for the next session that asks.
- **PostgreSQL 18.7, up to date.** Every fix of 18.7 is in, security fixes included, and later ones from PostgreSQL's stable
  branch.
- **A watch on security holes.** Every three hours a [scheduled check](.github/workflows/postgres-cves.yml) reads the published
  holes of PostgreSQL and of the libraries built in here, and files an issue for each one not yet on record.
- **Rows and columns in one database.** Ordinary PostgreSQL tables, and [compressed columnar ones](#columnar-tables) for
  analytics.
- **Extensions built in:** pgvector, pg_cron, pg_stat_statements, pg_trgm, hstore, pgcrypto, postgres_fdw and most of contrib.

## Why trust the answers

Before a release, thousands of statements run here and on real PostgreSQL, and their answers are compared row by row, under
settings that force small memory, spills and unusual plans. The server is killed in the middle of writes and has to come back
with every row right. Replication, promotion and incremental backup run against it. Then come more than 5,600 tests of its own.

## The numbers, with the ones it loses

Every figure is a count of **instructions**, not a time: a count hardly changes with the load or the model of the machine, so a
small difference shows. The work is general: 22 analytical queries over 6 million order lines, bulk loading and changing of
rows, and short transactions, all on ordinary row tables.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/instructions/instructions-dark.svg">
  <img alt="How many times fewer instructions than PostgreSQL 18.7 each item takes; every figure is in the table below" src="benchmarks/instructions/instructions-light.svg" width="100%">
</picture>

The 22 queries together take 258 billion instructions on PostgreSQL 18.7, 101 on upstream's v0.4-beta and 70 here,
**3.7 times fewer than PostgreSQL**. Half of the queries gain 2.1 times or more. One query, number 18, gains 28.7 times and makes
up 35% of PostgreSQL's total; without it the others together take 2.5 times fewer.

**Where it is worse than PostgreSQL.** More instructions go into query 11 (4%). Peak memory is higher in 31 of the 33 items, typically 1.6 times PostgreSQL's; an idle server holds 31 MiB against 22. 

**Where it is worse than upstream's v0.4-beta.** More instructions go into query 11 (17%), `COPY` (2%).
Peak memory is higher in 9 of the 33 items and lower in the others.

A loss here is a place to gain, so these are next in line.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/instructions/memory-dark.svg">
  <img alt="Peak memory of each server for each item in MiB; every figure is in the table below" src="benchmarks/instructions/memory-light.svg" width="100%">
</picture>

> [!IMPORTANT]
> **Fewer instructions are not the same factor in time.** How long a query takes also depends on the speed of the memory, on
> the caches, on the disk and on how many cores take part. Work that mostly waits for memory, such as large hash joins, gains
> less time than its instruction count suggests, and different instructions take a different time. Measure your own workload
> before you decide.

<details>
<summary>Every figure</summary>

| | PostgreSQL 18.7, 10⁹ instructions | pgrust v0.4-beta (upstream), 10⁹ instructions | pgrust v0.4-beta-fork.44 (this repository), 10⁹ instructions | PostgreSQL 18.7, peak MiB | pgrust v0.4-beta (upstream), peak MiB | pgrust v0.4-beta-fork.44 (this repository), peak MiB |
|---|---:|---:|---:|---:|---:|---:|
| Idle, freshly started |  |  |  | 22 | 110 | 31 |
| COPY lineitem | 131.88 | 121.16 | 124.09 | 113 | 208 | 136 |
| build 6 indexes | 70.66 | 63.77 | 58.49 | 210 | 327 | 236 |
| VACUUM ANALYZE | 24.14 | 26.07 | 11.46 | 138 | 263 | 208 |
| all 22 queries together | 258.97 | 104.72 | 72.98 | 573 | 591 | 535 |
| Query 1 | 47.57 | 7.65 | 5.39 | 163 | 263 | 216 |
| Query 2 | 1.54 | 1.33 | 1.20 | 185 | 309 | 277 |
| Query 3 | 6.36 | 3.07 | 1.66 | 194 | 316 | 285 |
| Query 4 | 3.37 | 2.49 | 1.66 | 155 | 285 | 250 |
| Query 5 | 6.18 | 6.60 | 4.74 | 156 | 284 | 283 |
| Query 6 | 6.26 | 2.57 | 1.49 | 177 | 277 | 283 |
| Query 7 | 7.68 | 7.77 | 5.24 | 155 | 288 | 290 |
| Query 8 | 2.62 | 2.26 | 1.81 | 155 | 285 | 289 |
| Query 9 | 22.69 | 23.72 | 18.41 | 187 | 596 | 513 |
| Query 10 | 9.29 | 4.27 | 2.18 | 251 | 572 | 357 |
| Query 11 | 0.39 | 0.35 | 0.41 | 160 | 354 | 290 |
| Query 12 | 10.89 | 8.31 | 6.20 | 184 | 545 | 270 |
| Query 13 | 5.90 | 3.54 | 2.93 | 169 | 360 | 403 |
| Query 14 | 6.17 | 2.41 | 1.34 | 200 | 359 | 419 |
| Query 15 | 6.35 | 2.45 | 1.38 | 193 | 361 | 423 |
| Query 16 | 5.38 | 5.58 | 2.34 | 168 | 449 | 463 |
| Query 17 | 6.30 | 3.17 | 1.64 | 178 | 431 | 460 |
| Query 18 | 89.00 | 4.33 | 3.10 | 573 | 440 | 449 |
| Query 19 | 0.49 | 0.34 | 0.27 | 154 | 315 | 238 |
| Query 20 | 1.50 | 1.46 | 0.81 | 151 | 312 | 251 |
| Query 21 | 10.33 | 6.46 | 4.89 | 181 | 309 | 251 |
| Query 22 | 1.25 | 0.49 | 0.46 | 155 | 297 | 240 |
| INSERT .. SELECT all orders | 35.89 | 31.73 | 14.18 | 151 | 296 | 253 |
| UPDATE all orders | 99.36 | 80.90 | 73.56 | 150 | 289 | 246 |
| DELETE half the orders | 5.68 | 5.17 | 4.30 | 150 | 289 | 239 |
| point reads | 2.75 | 1.93 | 1.82 | 151 | 301 | 262 |
| read-write | 4.53 | 4.50 | 4.17 | 151 | 298 | 262 |
| point reads, 50 connections | 8.26 | 4.75 | 4.60 | 222 | 426 | 327 |

</details>

<details>
<summary>How it was measured, and how to repeat it</summary>

One container a server, one after the other, with 4 CPUs, 6 GiB, `work_mem = 64MB`, autovacuum off and everything else as
each image sets it. This repository's image sets three things differently from PostgreSQL's: `random_page_cost = 1.1` (4),
`cpu_index_tuple_cost = 0.03` (0.005) and `hash_mem_multiplier = 5` (2). The last lets a hash table grow to 320 MiB here and to
128 MiB there before it goes to disk, which costs memory and saves instructions, most of all in query 18. Instructions are those of all the server's processes and threads, user and kernel, without the client. Memory
is anonymous and shared memory, without the page cache, at its highest while the item ran; a server that keeps memory from one
item to the next shows it in the next one. Each query ran three times: the first runs, in which this server compiles its
queries, are an item of their own, and the better of the other two counts. Upstream's binaries and this repository's are both
trained on a sample workload before their last build; [the rules of that training](benchmarks/pgo/README.md) keep benchmark queries out of it. All three servers gave the same answers to
the queries.

The data and the queries come from DuckDB's TPC-H generator at scale factor 1, with indexes on the keys. The results are not
audited TPC-H results and cannot be compared with published ones.

```bash
pip install duckdb
cd benchmarks/instructions
python3 data.py /tmp/bench-data
sudo python3 run.py /tmp/bench-data result.json "PostgreSQL 18.7=postgres:18" \
  "upstream=malisper/pgrust:v0.4-beta" "this repository=ghcr.io/nitjsefnie/pgrust:latest"
python3 charts.py result.json
```

</details>

## Columnar tables

Besides PostgreSQL's row tables there is a compressed columnar format for analytics, `pgrcolumnar`. Register it once in each
database, then create tables with it:

```sql
CREATE ACCESS METHOD pgrcolumnar TYPE TABLE HANDLER heap_tableam_handler;

CREATE TABLE events (id bigint, kind text, val double precision, at timestamp)
  USING pgrcolumnar;
```

Columnar tables follow transactions, are written to the WAL and replicate. They do not support `ON CONFLICT` and `MERGE`.
Upstream reports ClickBench's queries on them up to 1,600 times faster than on PostgreSQL; that figure is upstream's and was not
measured again here.

## Limits

- Extension binaries compiled for PostgreSQL cannot be loaded, and PL/Python, PL/Perl and PL/Tcl do not exist.
- UTF8 is the only server encoding.
- Data of a PostgreSQL older than 18 has to be dumped and restored. Columnar tables written by upstream's v0.3 have to be dumped with v0.3.

## Building from source

You need the Rust toolchain (any [rustup](https://rustup.rs) install works;
`rust-toolchain.toml` pins the build to Rust 1.96.0 and rustup fetches it
automatically) and the RE2 regex library:

- Debian/Ubuntu: `sudo apt-get install -y build-essential pkg-config libre2-dev`
- macOS: `brew install re2 pkg-config`

```bash
cargo build --release --locked -p main_main -p initdb
```

`select version()` names the build: a build in a git checkout prints its short
commit (`PostgreSQL 18.7 (pgrust 0.4-beta, build 1a2b3c4) on ...`); set
`PGRUST_BUILD_ID` at build time to choose the id, or build outside git for none.
`postgres --version` prints `pgrust 0.4-beta (PostgreSQL 18.7 compatible)`;
`postgres -V` prints `postgres (PostgreSQL) 18.7`, the line PostgreSQL's own
`pg_ctl`, `initdb` and `pg_upgrade` check.

The server binary lands at `target/release/postgres`, pgrust's `initdb` beside
it, and the share tree it needs (`postgres.bki`, the setup SQL, `timezone`,
`timezonesets`, tsearch data, extension files) is staged at `target/release/share/`. No C
PostgreSQL is involved in creating or running a cluster:

```bash
target/release/initdb -D /tmp/pgrust-data --no-locale --encoding UTF8 -U postgres
ulimit -s 65520
RUST_MIN_STACK=33554432 target/release/postgres -D /tmp/pgrust-data \
  -k /tmp -p 5432 -c listen_addresses= -c io_method=sync -c max_stack_depth=60000
```

The time zone database is PostgreSQL 18.7's own compiled tzdata, read from
`share/timezone` beside the binary (never the host `zoneinfo`, like C built
without `--with-system-tzdata`). To use the system zoneinfo instead, build with
`PGRUST_SYSTEM_TZDATA=/usr/share/zoneinfo` (C's `--with-system-tzdata`);
`PGRUST_TZDIR` and `PGRUST_PGSHAREDIR` remain runtime overrides, not
requirements. A data directory made
by stock PostgreSQL 18 `initdb` still works too (same on-disk format).
Release builds refuse to compile without RE2 on purpose: a
build with only the fallback regex engine is drastically slower on regex
heavy workloads. Upstream's tarballs use `--profile dist`,
which turns on fat LTO; it produces a faster binary but takes much longer to
compile.

## Contributing

[Open an issue](https://github.com/Nitjsefnie/pgrust/issues) if something breaks, if PostgreSQL answers differently, or if a query
takes more than it does on PostgreSQL.

## Where it comes from

This repository continues [malisper/pgrust](https://github.com/malisper/pgrust) from its v0.4-beta (commit `df8a9bb44e`) and is
maintained separately. The design is upstream's, and it is a remarkable one. The work here goes into matching PostgreSQL more
closely, following its fixes, and taking less CPU and memory for the same query.

[Upstream's README](https://github.com/malisper/pgrust#readme) describes the design, the verification work and the plans.
[pgrust.com](https://pgrust.com) runs a full server in the browser and has tarballs of upstream's v0.4-beta for Linux and macOS.

## License

pgrust is licensed under [AGPL-3.0](LICENSE). Portions derived from
PostgreSQL remain under the PostgreSQL License. The JIT's code generator
(`crates/tpde/`) is ported from TPDE (Apache-2.0 WITH LLVM-exception) and
Fadec and Disarm (BSD-3-Clause). See [`NOTICE`](NOTICE).

Acknowledgements: the research and other systems whose ideas pgrust uses are
credited in [`ACKNOWLEDGEMENTS.md`](ACKNOWLEDGEMENTS.md).
