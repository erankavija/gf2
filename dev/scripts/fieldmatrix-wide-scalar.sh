#!/usr/bin/env bash
# Time matched scalar FieldMatrix cells for @/issue/f258468e.
set -euo pipefail

case "${1-}" in
    "")
        if [[ -z "${GF2_BENCH_WINDOW:-}" ]]; then
            echo "Run fieldmatrix-wide-scalar.sh in the benchmark window, or use --smoke." >&2
            exit 3
        fi
        ;;
    --smoke) ;;
    *)
        echo "Usage: $0 [--smoke]" >&2
        exit 2
        ;;
esac

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$(git -C "$script_dir" rev-parse --show-toplevel)"
report=$(cargo bench --locked -p gf2-core --no-default-features --features rand \
    --bench fieldmatrix_ple --bench fieldmatrix_solve --no-run --message-format=json |
    python3 -c '
import json
import sys

for line in sys.stdin:
    row = json.loads(line)
    if row["reason"] == "compiler-artifact" and row.get("executable"):
        print(row["target"]["name"], row["executable"], sep="\t")
')
declare -A executables
while IFS=$'\t' read -r name executable; do
    if [[ -n "$name" ]]; then
        executables[$name]=$executable
    fi
done <<< "$report"

if [[ "${1-}" == --smoke ]]; then
    runner=(taskset -c "${GF2_CCX1_CPUS:-6-11}")
    mode=(--test)
    run_kind=smoke
else
    runner=(env GF2_BENCH=1 "$script_dir/ccx1-bench-flock.sh")
    mode=(--bench --discard-baseline)
    run_kind=window
fi

printf 'host=%s cpus=%s mode=%s backend=scalar fields=Fp_251,Gf2m8 dimensions=64,256 regime=uniform\n' \
    "$(hostname)" "${GF2_CCX1_CPUS:-6-11}" "$run_kind"
for name in fieldmatrix_ple fieldmatrix_solve; do
    if [[ ! -x "${executables[$name]:-}" ]]; then
        echo "Cargo did not report the $name benchmark executable." >&2
        exit 1
    fi
    case "$name" in
        fieldmatrix_ple) operations=pluq ;;
        fieldmatrix_solve) operations='(invert|solve)' ;;
    esac
    filter="^${operations}/(Fp_251|Gf2m8)/uniform/(64|256)$"
    "${runner[@]}" "${executables[$name]}" "$filter" "${mode[@]}" --noplot --color never
done
