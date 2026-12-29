#!/bin/sh
# cargo starts every program through this (.cargo/config.toml, `runner`). A test program gets a temporary folder of its own
# below the target directory, removed when it ends; what a killed one left goes with the next.
case "$1" in */deps/*) ;; *) exec "$@" ;; esac
all="${1%/deps/*}/tmp"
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
