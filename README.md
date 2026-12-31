<h1 align="center">pgrust</h1>

<p align="center">
  <strong>PostgreSQL 18, rewritten in Rust</strong>
</p>

<p align="center">
  <img alt="Postgres 18.7" src="https://img.shields.io/badge/Postgres-18.7-336791">
  <img alt="Version: v0.4-beta-fork.52" src="https://img.shields.io/badge/version-v0.4--beta--fork.52-blue">
  <a href="LICENSE"><img alt="License: AGPL-3.0" src="https://img.shields.io/badge/license-AGPL--3.0-blue"></a>
</p>

**Your PostgreSQL, doing the same work with far fewer instructions.** Same SQL, same wire protocol, same `psql`, same drivers
and ORMs. Underneath, a new engine: queries are compiled to machine code, connections are threads instead of processes, and
one budget rules all memory.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/instructions/summary-dark.svg">
  <img alt="125 queries of every kind: for a query PostgreSQL 18.7 takes 100% of the instructions, upstream's v0.4-beta 55%, this repository 36%, by the geometric mean" src="benchmarks/instructions/summary-light.svg" width="100%">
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

## The numbers

Work is counted in **instructions**, not in time: a count hardly changes with the load or the model of the machine, so a
small difference shows. The work is general: 125 queries over 6 million order lines, five for each of 25 kinds of SQL, from
joins and window functions to JSON, triggers and columnar tables, then bulk loading and changing of rows, and short
transactions. A kind of SQL is one row of the charts, and every query that takes more instructions here than on PostgreSQL has
a row of its own.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/instructions/instructions-dark.svg">
  <img alt="How many times fewer instructions than PostgreSQL 18.7 each kind of SQL takes; every figure is in the table below" src="benchmarks/instructions/instructions-light.svg" width="100%">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/instructions/memory-dark.svg">
  <img alt="Peak memory of each server for each kind of SQL in MiB; every figure is in the table below" src="benchmarks/instructions/memory-light.svg" width="100%">
</picture>

> [!IMPORTANT]
> **Fewer instructions are not the same factor in time.** How long a query takes also depends on the speed of the memory, on
> the caches, on the disk and on how many cores take part. Work that mostly waits for memory, such as large hash joins, gains
> less time than its instruction count suggests, and different instructions take a different time. Measure your own workload
> before you decide.

<details>
<summary>Every figure</summary>

| | PostgreSQL 18.7, 10⁹ instructions | pgrust v0.4-beta (upstream), 10⁹ instructions | pgrust v0.4-beta-fork.52 (this repository), 10⁹ instructions | PostgreSQL 18.7, peak MiB | pgrust v0.4-beta (upstream), peak MiB | pgrust v0.4-beta-fork.52 (this repository), peak MiB |
|---|---:|---:|---:|---:|---:|---:|
| Idle, freshly started |  |  |  | 20 | 113 | 17 |
| COPY lineitem | 131.97 | 121.30 | 124.10 | 113 | 212 | 121 |
| build 6 indexes | 71.45 | 64.13 | 59.56 | 208 | 309 | 200 |
| VACUUM ANALYZE | 24.66 | 26.31 | 11.80 | 138 | 281 | 147 |
| every query | 2,112.76 | 1,533.87 | 810.86 | 706 | 1,606 | 372 |
| Reports over joins: query 1 | 47.63 | 7.65 | 5.40 | 163 | 261 | 141 |
| Reports over joins: query 9 | 22.83 | 23.94 | 15.49 | 187 | 552 | 166 |
| Reports over joins: query 10 | 9.32 | 4.32 | 2.37 | 250 | 509 | 238 |
| Reports over joins: query 12 | 10.90 | 8.36 | 6.22 | 184 | 517 | 161 |
| Reports over joins: query 13 | 5.93 | 3.55 | 3.13 | 167 | 356 | 205 |
| Reports against a total: query 2 | 1.55 | 1.24 | 1.20 | 185 | 351 | 185 |
| Reports against a total: query 11 | 0.40 | 0.38 | 0.41 | 161 | 336 | 168 |
| Reports against a total: query 15 | 6.37 | 2.46 | 1.41 | 192 | 320 | 174 |
| Reports against a total: query 17 | 6.33 | 3.20 | 1.69 | 177 | 320 | 167 |
| Reports against a total: query 18 | 89.83 | 4.60 | 3.25 | 571 | 510 | 279 |
| Reports with conditions: query 16 | 5.40 | 5.71 | 0.93 | 168 | 419 | 196 |
| Reports with conditions: query 19 | 0.50 | 0.38 | 0.27 | 154 | 416 | 168 |
| Reports with conditions: query 20 | 1.51 | 1.48 | 0.84 | 150 | 408 | 171 |
| Reports with conditions: query 21 | 10.32 | 6.54 | 4.96 | 181 | 397 | 168 |
| Reports with conditions: query 22 | 1.25 | 0.50 | 0.46 | 155 | 368 | 164 |
| Scans: a range and a list | 10.41 | 6.19 | 4.35 | 178 | 275 | 164 |
| Scans: a pattern in the middle | 3.08 | 2.56 | 2.23 | 153 | 274 | 164 |
| Scans: many alternatives | 11.61 | 9.94 | 7.35 | 178 | 275 | 164 |
| Scans: arithmetic on every row | 39.65 | 43.03 | 27.00 | 178 | 274 | 164 |
| Scans: whole rows of a slice | 1.24 | 0.42 | 0.23 | 154 | 273 | 163 |
| Grouping: few groups, many aggregates | 20.21 | 7.13 | 5.10 | 180 | 274 | 169 |
| Grouping: a group for every order | 30.48 | 5.37 | 4.11 | 282 | 503 | 286 |
| Grouping: text keys | 4.45 | 2.26 | 2.33 | 156 | 646 | 178 |
| Grouping: distinct values in each group | 41.83 | 21.82 | 5.86 | 241 | 1,136 | 311 |
| Grouping: a pivot with FILTER | 4.23 | 1.38 | 0.94 | 155 | 743 | 165 |
| Joins: a large table with a large one | 15.03 | 4.08 | 2.90 | 286 | 559 | 237 |
| Joins: LEFT JOIN, unmatched rows kept | 2.60 | 0.96 | 0.64 | 167 | 504 | 174 |
| Joins: FULL JOIN | 3.31 | 1.05 | 0.63 | 166 | 429 | 182 |
| Joins: what exists, less what does not | 2.67 | 1.80 | 1.22 | 157 | 399 | 175 |
| Joins: a range as the condition | 124.19 | 109.11 | 86.32 | 175 | 381 | 170 |
| Sorting: the top of two keys | 2.69 | 0.34 | 0.23 | 154 | 388 | 164 |
| Sorting: every row by a number | 36.37 | 26.15 | 8.99 | 241 | 832 | 228 |
| Sorting: every row by a text | 79.86 | 77.86 | 19.53 | 229 | 825 | 212 |
| Sorting: DISTINCT ON | 17.15 | 17.85 | 2.20 | 159 | 486 | 194 |
| Sorting: three keys in mixed directions | 4.62 | 1.53 | 1.24 | 209 | 708 | 188 |
| Window functions: a rank in each partition | 17.88 | 18.62 | 3.70 | 159 | 556 | 194 |
| Window functions: a running sum | 62.21 | 73.16 | 19.12 | 223 | 811 | 202 |
| Window functions: the row before and after | 21.06 | 18.03 | 4.05 | 159 | 537 | 197 |
| Window functions: a moving average | 23.68 | 25.78 | 10.49 | 159 | 452 | 194 |
| Window functions: a share of the whole | 10.19 | 5.90 | 5.03 | 200 | 517 | 245 |
| Set operations: UNION | 9.65 | 4.85 | 3.59 | 210 | 405 | 218 |
| Set operations: UNION ALL under an aggregate | 14.00 | 4.35 | 2.74 | 180 | 378 | 167 |
| Set operations: INTERSECT | 2.64 | 0.87 | 0.56 | 158 | 308 | 180 |
| Set operations: EXCEPT | 2.41 | 1.05 | 0.83 | 167 | 355 | 188 |
| Set operations: EXCEPT ALL and INTERSECT ALL | 6.00 | 3.78 | 2.53 | 182 | 367 | 221 |
| WITH: read twice | 3.53 | 1.36 | 1.21 | 198 | 395 | 201 |
| WITH: MATERIALIZED, joined with itself | 14.51 | 6.30 | 3.27 | 335 | 726 | 357 |
| WITH: three steps in a row | 51.67 | 10.52 | 6.38 | 407 | 805 | 377 |
| WITH: RECURSIVE, a counter | 2.14 | 3.47 | 1.21 | 164 | 468 | 177 |
| WITH: RECURSIVE, a tree | 1.39 | 1.37 | 1.23 | 173 | 494 | 177 |
| Subqueries: a scalar for each row | 13.70 | 1.19 | 1.09 | 175 | 492 | 201 |
| Subqueries: LATERAL, the last three | 14.10 | 7.57 | 4.46 | 175 | 421 | 172 |
| Subqueries: EXISTS with an inequality | 5.97 | 2.55 | 1.73 | 262 | 464 | 224 |
| Subqueries: NOT IN and ALL | 6.81 | 3.13 | 1.86 | 183 | 468 | 170 |
| Subqueries: ARRAY of a subquery | 17.04 | 11.32 | 7.50 | 175 | 464 | 171 |
| Grouping sets: ROLLUP | 45.34 | 31.52 | 24.12 | 160 | 469 | 175 |
| Grouping sets: CUBE | 20.99 | 12.00 | 9.47 | 162 | 353 | 172 |
| Grouping sets: GROUPING SETS with DISTINCT | 18.81 | 10.73 | 8.72 | 353 | 668 | 230 |
| Grouping sets: a ROLLUP over a join | 10.40 | 3.22 | 2.14 | 161 | 569 | 196 |
| Grouping sets: many groups in two sets | 8.50 | 4.29 | 3.71 | 275 | 479 | 283 |
| Statistics: a median in each group | 9.21 | 9.57 | 1.07 | 223 | 797 | 195 |
| Statistics: medians of many small groups | 14.24 | 16.25 | 4.34 | 159 | 481 | 193 |
| Statistics: several percentiles at once | 13.34 | 13.01 | 8.67 | 223 | 786 | 221 |
| Statistics: the most frequent value | 1.23 | 1.35 | 1.01 | 163 | 649 | 198 |
| Statistics: deviation and correlation | 51.44 | 28.48 | 25.35 | 180 | 476 | 169 |
| JSON: fields of a document | 1.92 | 2.10 | 1.90 | 170 | 334 | 169 |
| JSON: containment by an index | 1.23 | 0.38 | 0.39 | 177 | 349 | 190 |
| JSON: documents built and gathered | 9.23 | 8.39 | 8.30 | 173 | 444 | 190 |
| JSON: elements taken apart | 7.05 | 6.97 | 6.50 | 180 | 454 | 174 |
| JSON: JSON_TABLE | 5.40 | 5.96 | 2.80 | 186 | 436 | 200 |
| Text: a key by a regular expression | 56.59 | 7.56 | 6.37 | 155 | 400 | 167 |
| Text: words split and counted | 8.03 | 5.66 | 5.12 | 226 | 425 | 168 |
| Text: functions of a string | 25.80 | 18.05 | 15.54 | 154 | 424 | 167 |
| Text: full-text search | 0.86 | 0.96 | 0.90 | 153 | 424 | 167 |
| Text: a pattern by trigrams | 0.29 | 0.27 | 0.26 | 153 | 426 | 169 |
| Arrays and series: UNNEST and count | 5.43 | 2.80 | 2.73 | 207 | 477 | 187 |
| Arrays and series: arrays gathered | 14.64 | 6.90 | 6.62 | 242 | 1,129 | 205 |
| Arrays and series: overlap by an index | 0.71 | 0.88 | 0.73 | 154 | 664 | 171 |
| Arrays and series: a member of a long list | 1.80 | 1.60 | 1.17 | 160 | 581 | 176 |
| Arrays and series: a series | 5.31 | 0.38 | 0.29 | 215 | 535 | 169 |
| Dates: by month | 5.18 | 1.76 | 1.26 | 155 | 527 | 170 |
| Dates: a calendar with its gaps | 1.62 | 0.75 | 0.43 | 156 | 514 | 170 |
| Dates: parts of a date | 26.35 | 3.97 | 2.50 | 179 | 514 | 169 |
| Dates: formatted | 7.28 | 7.04 | 5.56 | 155 | 492 | 181 |
| Dates: intervals and ranges | 11.36 | 9.65 | 8.54 | 179 | 321 | 169 |
| Partitioned tables: one partition is enough | 0.32 | 0.07 | 0.05 | 154 | 334 | 169 |
| Partitioned tables: a group over all of them | 5.93 | 2.85 | 2.13 | 156 | 323 | 170 |
| Partitioned tables: in the order of an index | 0.63 | 0.54 | 0.47 | 151 | 320 | 170 |
| Partitioned tables: a join | 8.34 | 3.56 | 2.11 | 193 | 337 | 185 |
| Partitioned tables: a key without the partition's | 2.57 | 0.65 | 0.66 | 248 | 552 | 254 |
| Indexes: the index alone | 0.53 | 0.41 | 0.37 | 154 | 287 | 170 |
| Indexes: many single rows | 2.65 | 0.67 | 0.65 | 251 | 495 | 236 |
| Indexes: two bitmaps | 2.01 | 1.72 | 0.96 | 160 | 497 | 172 |
| Indexes: BRIN | 2.12 | 1.72 | 1.61 | 176 | 494 | 170 |
| Indexes: GiST, in a box and nearest | 0.79 | 1.09 | 0.96 | 152 | 495 | 171 |
| Writing: INSERT .. SELECT with two indexes | 7.05 | 7.11 | 2.76 | 151 | 495 | 181 |
| Writing: UPDATE from a join | 4.46 | 3.85 | 3.32 | 162 | 630 | 190 |
| Writing: DELETE with USING | 1.01 | 0.79 | 0.66 | 154 | 763 | 185 |
| Writing: ON CONFLICT DO UPDATE | 6.97 | 5.20 | 4.60 | 193 | 463 | 183 |
| Writing: MERGE | 10.07 | 7.92 | 7.17 | 174 | 459 | 203 |
| Constraints and triggers: a foreign key checked | 9.25 | 10.04 | 7.92 | 154 | 425 | 182 |
| Constraints and triggers: a cascade | 0.92 | 1.10 | 0.96 | 151 | 442 | 173 |
| Constraints and triggers: a trigger for each row | 2.66 | 6.43 | 3.05 | 152 | 428 | 173 |
| Constraints and triggers: checks and a generated column | 12.74 | 13.76 | 12.38 | 161 | 427 | 173 |
| Constraints and triggers: rows moved by a WITH query | 2.35 | 2.88 | 2.62 | 178 | 628 | 178 |
| Functions: SQL, for each row | 15.66 | 3.91 | 2.64 | 159 | 542 | 173 |
| Functions: PL/pgSQL, for each row | 12.67 | 16.10 | 10.37 | 178 | 451 | 182 |
| Functions: loops | 4.75 | 11.76 | 5.81 | 151 | 394 | 173 |
| Functions: a query in a loop | 14.66 | 11.08 | 7.01 | 151 | 395 | 174 |
| Functions: a cursor and caught errors | 4.28 | 10.50 | 3.79 | 151 | 426 | 180 |
| Column store: two columns of sixteen | 9.44 | 0.29 | 0.32 | 179 | 1,202 | 205 |
| Column store: a slice by date | 5.64 | 0.02 | 0.02 | 180 | 504 | 209 |
| Column store: text and distinct values | 153.07 | 3.31 | 2.55 | 241 | 914 | 253 |
| Column store: a join with a row table | 10.56 | 1.48 | 1.11 | 287 | 949 | 271 |
| Column store: the top rows | 8.52 | 0.89 | 0.92 | 176 | 1,129 | 221 |
| Little memory: a join that spills | 22.23 | 10.97 | 8.42 | 163 | 1,341 | 200 |
| Little memory: a sort that spills | 57.24 | 78.36 | 17.64 | 161 | 979 | 192 |
| Little memory: groups that spill | 8.36 | 6.68 | 5.47 | 159 | 855 | 193 |
| Little memory: distinct values that spill | 91.30 | 93.84 | 35.69 | 164 | 872 | 203 |
| Little memory: a window that spills | 9.00 | 10.22 | 7.29 | 164 | 924 | 198 |
| Definitions: an index on text | 74.20 | 92.27 | 36.84 | 230 | 917 | 260 |
| Definitions: a partial index on an expression | 81.06 | 82.61 | 77.49 | 217 | 942 | 259 |
| Definitions: a table from a query | 48.91 | 110.15 | 7.80 | 712 | 1,051 | 326 |
| Definitions: a column of another type | 12.73 | 12.67 | 11.62 | 215 | 1,007 | 260 |
| Definitions: a materialized view refreshed | 13.85 | 15.91 | 15.94 | 206 | 920 | 226 |
| INSERT .. SELECT all orders | 128.49 | 135.13 | 56.88 | 152 | 919 | 194 |
| UPDATE all orders | 229.73 | 228.17 | 135.06 | 151 | 814 | 187 |
| DELETE half the orders | 5.80 | 5.29 | 4.42 | 151 | 813 | 181 |
| point reads | 2.87 | 2.17 | 1.75 | 152 | 830 | 182 |
| read-write | 4.73 | 5.76 | 4.10 | 151 | 830 | 185 |
| point reads, 50 connections | 8.60 | 5.42 | 4.58 | 223 | 922 | 234 |

</details>

<details>
<summary>How it was measured, and how to repeat it</summary>

One container a server, one after the other, with 4 CPUs, 6 GiB, `work_mem = 64MB`, autovacuum off and everything else as
each image sets it. This repository's image sets three things differently from PostgreSQL's: `random_page_cost = 1.1` (4),
`cpu_index_tuple_cost = 0.03` (0.005) and `hash_mem_multiplier = 5` (2). The last lets a hash table grow to 320 MiB here and to
128 MiB there before it goes to disk, which costs memory and saves instructions, most of all in TPC-H's query 18. Instructions are those of all the server's processes and threads, user and kernel, without the client. Memory
is anonymous and shared memory, without the page cache, at its highest while the item ran; a server that keeps memory from one
item to the next shows it in the next one. Each query ran three times: the first runs, in which this server compiles its
queries, are an item of their own, and the better of the other two counts. Upstream's binaries and this repository's are both
trained on a sample workload before their last build; [the rules of that training](benchmarks/pgo/README.md) keep benchmark queries out of it. All three servers gave the same answers to
the queries.

The data come from DuckDB's TPC-H generator at scale factor 1, with indexes on the keys. So do 15 of the queries; the seven
others of TPC-H repeat a shape. The rest are in [shapes.sql](benchmarks/instructions/shapes.sql). The results are not audited
TPC-H results and cannot be compared with published ones.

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
