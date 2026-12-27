#!/bin/bash
# run-batch.sh <results-file> <harness>... — strictly serial (one solver at a
# time, mandatory memory protocol). Extra flags via PGRUST_KANI_EXTRA (space-split).
set -u
cd "$(dirname "$0")"
OUT="$1"; shift
for H in "$@"; do
    # shellcheck disable=SC2086
    ./run-one.sh "$H" ${PGRUST_KANI_EXTRA:-${KANI_EXTRA:-}} >>"$OUT"
done
echo "BATCH-DONE $*" >>"$OUT"
