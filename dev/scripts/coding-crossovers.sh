#!/usr/bin/env bash
# Compare warmed encoding and decoding calls on the queue runner's pinned CPUs.
set -euo pipefail
if [[ $# == 1 && $1 == --check ]]; then
    exec cargo bench --locked -p gf2-coding --features tuning-profile --bench coding_crossovers -- --check
fi
[[ $# == 0 && ${GF2_BENCH_WINDOW:-} == 1 ]] || { echo "use --check, or run in the benchmark window" >&2; exit 2; }
printf '# host=%s\n' "$(hostname)"
exec "$(dirname "$0")/ccx1-bench-flock.sh" cargo bench --locked -p gf2-coding --features tuning-profile --bench coding_crossovers -- --measure
