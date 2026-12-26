#!/usr/bin/env bash
# pgo-train.sh BIN_DIR CORPUS_DIR: runs the training corpus (benchmarks/pgo) on the server of BIN_DIR, built with
# -Cprofile-generate, on a cluster of its own; the profile files go where LLVM_PROFILE_FILE says. Run as a user other than
# root. psql and pgbench are any PostgreSQL's from PATH (oltp-ext.sql is left out: it needs psql 18, and pgbench runs the extended
# protocol).
set -euo pipefail
bin=$1 corpus=$2 data=$(mktemp -d) log=$2/server.log
export PGHOST=$data PGPORT=5499 PGUSER=postgres PGDATABASE=postgres RUST_MIN_STACK=33554432
ulimit -s 65520 || true
"$bin/initdb" -D "$data/db" --locale=C --encoding=UTF8 -U postgres > /dev/null
# the last three as the image sets them
"$bin/postgres" -D "$data/db" -k "$data" -p 5499 -c listen_addresses= -c max_wal_size=8GB -c fsync=off \
    -c random_page_cost=1.1 -c cpu_index_tuple_cost=0.03 -c hash_mem_multiplier=5 > "$log" 2>&1 &
server=$!
for _ in $(seq 240); do "$bin/pg_isready" -q && break; sleep 0.5; done
"$bin/pg_isready" -q || { cat "$log"; exit 1; }

# A statement that fails is not trained, so it is counted; many of them mean that the corpus or the server is broken.
leg() {
    local name=$1; shift
    local from=$SECONDS
    "$@" > /dev/null 2>> "$corpus/errors.txt" || echo "leg $name: exit $?" >> "$corpus/errors.txt"
    echo "pgo-train: $name $((SECONDS - from)) s"
}
touch "$corpus/errors.txt"
# The corpus's fact tables are columnar. The same tables and statements run again as ordinary tables with the usual keys: most
# databases hold nothing else.
{
    sed 's/ USING pgrcolumnar WITH ([^)]*)//' "$corpus/analytics-fixture.sql"
    echo 'ALTER TABLE tenants ADD PRIMARY KEY (tenant_id); ALTER TABLE app_users ADD PRIMARY KEY (user_id);'
    echo 'ALTER TABLE events ADD PRIMARY KEY (event_id); CREATE INDEX ON events (user_id); CREATE INDEX ON events (tenant_id, occurred_at);'
    echo 'VACUUM ANALYZE;'
} > "$corpus/row-fixture.sql"
if grep -q 'USING pgrcolumnar' "$corpus/row-fixture.sql"; then echo "pgo-train: a columnar table left in the row fixture"; exit 1; fi
psql -Xqc 'create database row_tables'
leg row-fixture psql -Xq -d row_tables -f "$corpus/row-fixture.sql"
rm -f "$corpus"/fixture-*.tsv
leg row-serial psql -Xq -d row_tables -f "$corpus/analytics-serial.sql"
leg row-runtime psql -Xq -d row_tables -f "$corpus/analytics-runtime.sql"
leg fixture psql -Xq -f "$corpus/analytics-fixture.sql"
rm -f "$corpus"/fixture-*.tsv
leg serial psql -Xq -f "$corpus/analytics-serial.sql"
leg runtime psql -Xq -f "$corpus/analytics-runtime.sql"
leg oltp-schema psql -Xq -f "$corpus/oltp-schema.sql"
leg oltp-main psql -Xq -f "$corpus/oltp-main.sql"
leg oltp-txn psql -Xq -f "$corpus/oltp-txn.sql"
for _ in 1 2 3 4; do psql -Xq -f "$corpus/oltp-mc.sql" > /dev/null 2>> "$corpus/errors.txt" & clients+=($!); done
wait "${clients[@]}"
for script in point const write; do
    for protocol in simple extended prepared; do
        leg "$script-$protocol" pgbench -n -M "$protocol" -c 4 -j 2 -t 2000 -f "$corpus/oltp-prep-$script.pgbench"
    done
done
leg vacuum psql -Xqc "vacuum analyze"
kill -INT "$server"
wait "$server"
errors=$(grep -c 'ERROR\|FATAL\|leg ' "$corpus/errors.txt" || true)
echo "pgo-train: $errors errors"
sort "$corpus/errors.txt" | uniq -c | sort -rn | head -20
[ "$errors" -lt 25 ]
