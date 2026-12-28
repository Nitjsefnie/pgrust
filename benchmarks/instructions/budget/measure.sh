#!/usr/bin/env bash
# measure.sh BIN_DIR OUT_DIR: the instructions each workload beside this file costs the server of BIN_DIR, counted by callgrind
# in single-user mode, so that one process on one thread does the work. Writes OUT_DIR/<workload>.count, and the answers and
# valgrind's own output to OUT_DIR/<workload>.log. Run as root on Debian with the server image's libraries and valgrind.
set -euo pipefail
bin=$1 out=$2 here=$(cd "$(dirname "$0")" && pwd) work=$(mktemp -d)
cp -r "$bin" "$work/bin"
chown -R nobody "$work"
as_nobody=(setpriv --reuid=nobody --regid=nogroup --clear-groups env "HOME=$work" RUST_MIN_STACK=33554432)
"${as_nobody[@]}" "$work/bin/initdb" -D "$work/ready" --locale=C --encoding=UTF8 -U postgres > "$out/initdb.log"
"${as_nobody[@]}" "$work/bin/postgres" --single -D "$work/ready" postgres < "$here/setup.sql" > "$out/setup.log" 2>&1

measure() {
    local name=$1 log=$out/$1.log
    cp -a "$work/ready" "$work/$name"
    "${as_nobody[@]}" valgrind --tool=callgrind --callgrind-out-file=/dev/null \
        "$work/bin/postgres" --single -D "$work/$name" postgres < "$here/$name.sql" > "$log" 2>&1
    sed -n 's/^==[0-9]*== Collected : \([0-9]*\)$/\1/p' "$log" > "$out/$name.count"
}
running=()
for file in "$here"/*.sql; do
    name=$(basename "$file" .sql)
    if [ "$name" != setup ]; then measure "$name" & running+=($!); fi
done
status=0
for one in "${running[@]}"; do wait "$one" || status=1; done
if grep -E ' (ERROR|FATAL|PANIC):' "$out"/*.log; then status=1; fi
exit "$status"
