#!/bin/sh
case "$1" in */deps/*) ;; *) exec "$@" ;; esac
all="${1%/*/deps/*}/t"
for dir in "$all"/*; do
    [ ! -d "$dir" ] || kill -0 "${dir##*/}" 2> /dev/null || rm -rf "$dir"
done
export TMPDIR="$all/$$"
rm -rf "$TMPDIR"
mkdir -p "$TMPDIR" || exit
"$@"
status=$?
rm -rf "$TMPDIR"
exit "$status"
