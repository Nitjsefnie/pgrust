#!/bin/sh
case "$1" in */deps/*) ;; *) exec "$@" ;; esac
all="${1%/*/deps/*}/t"
for dir in "$all"/*; do
    [ ! -d "$dir" ] || kill -0 "${dir##*/}" 2> /dev/null || rm -rf "$dir"
done
export TMPDIR="$all/$$"
rm -rf "$TMPDIR"
mkdir -p "$TMPDIR" || exit
# one by one: they share the process's statics
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-1}"
"$@"
status=$?
rm -rf "$TMPDIR"
exit "$status"
