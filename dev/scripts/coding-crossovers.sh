#!/usr/bin/env bash
# Compare warmed encoding and decoding calls on the queue runner's pinned CPUs.
set -euo pipefail
case "$#:${1-}" in
    1:--check) mode=--check ;;
    0:)
        [[ ${GF2_BENCH_WINDOW:-} == 1 ]] || { echo "use --check, or run in the benchmark window" >&2; exit 2; }
        mode=--measure ;;
    *) echo "use --check, or run in the benchmark window" >&2; exit 2 ;;
esac

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$(git -C "$script_dir" rev-parse --show-toplevel)"
executable=$(cargo bench --locked -p gf2-coding --features tuning-profile \
    --bench coding_crossovers --no-run --message-format=json |
    python3 -c '
import json
import sys

matches = []
for line in sys.stdin:
    row = json.loads(line)
    if row["reason"] == "compiler-artifact" and row.get("executable") and row["target"]["name"] == "coding_crossovers":
        matches.append(row["executable"])
if len(matches) != 1:
    sys.exit(f"Expected one coding_crossovers executable, found {len(matches)}")
print(matches[0])
')
# Keep a private copy so another Cargo invocation cannot replace the hashed executable.
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
cp -- "$executable" "$stage/coding_crossovers"
executable="$stage/coding_crossovers"
digest=$(sha256sum -- "$executable")
# Match the workspace Cargo default when launching the benchmark directly.
export RAYON_NUM_THREADS=${RAYON_NUM_THREADS:-4}
printf '# host=%s cpus=%s executable_sha256=%s mode=%s rayon_threads=%s\n' \
    "$(hostname)" "${GF2_CCX1_CPUS:-6-11}" "${digest%% *}" "$mode" "$RAYON_NUM_THREADS"
if [[ $mode == --check ]]; then
    "$executable" "$mode"
else
    "$script_dir/ccx1-bench-flock.sh" "$executable" "$mode"
fi
