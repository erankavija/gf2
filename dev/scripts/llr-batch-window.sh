#!/usr/bin/env bash
# Compare the scalar and AVX2 LLR batch arms for @/issue/e1ff915f.
set -euo pipefail

if [[ -z "${GF2_BENCH_WINDOW:-}" ]]; then
    echo "Run llr-batch-window.sh in the benchmark window." >&2
    exit 3
fi

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$(git -C "$script_dir" rev-parse --show-toplevel)"
executable=$(cargo bench --locked -p gf2-coding --bench llr_simd --no-run --message-format=json |
    python3 -c '
import json
import sys

artifacts = (json.loads(line) for line in sys.stdin)
path, = (row["executable"] for row in artifacts
         if row["reason"] == "compiler-artifact"
         and row["target"]["name"] == "llr_simd"
         and row.get("executable"))
print(path)
')
filter='^llr_(saturate|hard_decision)_batch/(scalar|avx2)/'
inventory=$("$executable" "$filter" --list)
for operation in saturate hard_decision; do
    if [[ "$inventory" != *"llr_${operation}_batch/avx2/"* ]]; then
        echo "The AVX2 $operation arm is unavailable on this host." >&2
        exit 1
    fi
done

printf 'host=%s cpus=%s criterion_samples=20 warmup_s=1 measurement_s=2\n' \
    "$(hostname)" "${GF2_CCX1_CPUS:-6-11}"
GF2_BENCH=1 "$script_dir/ccx1-bench-flock.sh" "$executable" "$filter" \
    --bench --discard-baseline --noplot --color never \
    --sample-size 20 --warm-up-time 1 --measurement-time 2
