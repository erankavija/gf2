#!/usr/bin/env bash
# Routed bit-backend operations at 3 to 8 words, SIMD threshold 4 against the
# default 8 (@/issue/06ed1a14).
#
# Arm 8 is the default release build and arm 4 the same build with
# RUSTFLAGS="--cfg gf2_tuning_baked", the only differing constant being
# `SIMD_MIN_WORDS`; both enable only the `simd` feature. Each binary reports
# its threshold through `select_backend_for_size` and the script refuses on a
# mismatch. The 42 cells (six word counts, six public routed operations and
# `resolve_xor_sources`) run on one pinned core with the arms alternating over
# BIT_SIMD_ROUNDS rounds (default 7), each run BIT_SIMD_ITERATIONS calls per
# cell (default 20000000). The CPU is BIT_SIMD_CPU (default 8).
#
# Inside a benchmark window (GF2_BENCH_WINDOW=1) the measurement re-runs under
# ccx1-bench-flock.sh and is labelled a window result. Outside one the script
# measures unlocked and labels the output an indication. --dry-run is one
# round of 100000 calls per cell, an indication of the harness only.
#
# Output goes to $BIT_SIMD_OUT (default target/bit-simd-threshold), outside the
# tracked tree: cells.csv, summary.md, which records harness, configuration,
# host model and commit.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
cd "$repo"
cpu="${BIT_SIMD_CPU:-8}"
rounds="${BIT_SIMD_ROUNDS:-7}"
iterations="${BIT_SIMD_ITERATIONS:-20000000}"
if [[ "${1:-}" == --dry-run ]]; then
    rounds=1
    iterations=100000
    shift
fi
out="${BIT_SIMD_OUT:-$repo/target/bit-simd-threshold}"
mode=indication
[[ "${GF2_BENCH_WINDOW:-}" == 1 ]] && mode=window

if [[ "${1:-}" != --measure ]]; then
    mkdir -p "$out"
    for arm in 8 4; do
        flags=""
        [[ $arm == 4 ]] && flags="--cfg gf2_tuning_baked"
        RUSTFLAGS="$flags" CARGO_TARGET_DIR="$out/target-arm$arm" \
            cargo build --locked --release --quiet -p bit-simd-threshold
        got=$("$out/target-arm$arm/release/bit-simd-threshold" threshold)
        if [[ "$got" != "$arm" ]]; then
            echo "bit-simd-threshold: arm $arm build selects SIMD from $got words" >&2
            exit 1
        fi
    done
    if [[ $mode == window ]]; then
        flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"
        exec "$flock" env BIT_SIMD_ROUNDS="$rounds" BIT_SIMD_ITERATIONS="$iterations" \
            bash "$here/compare.sh" --measure
    fi
fi

csv="$out/cells.csv"
echo "arm,round,operation,words,iterations,ns_per_call" >"$csv"
for round in $(seq 1 "$rounds"); do
    if ((round % 2)); then order=(8 4); else order=(4 8); fi
    for arm in "${order[@]}"; do
        taskset -c "$cpu" "$out/target-arm$arm/release/bit-simd-threshold" \
            measure "$arm" "$round" "$iterations" | tail -n +2 >>"$csv"
    done
done

python3 -I - "$csv" "$out/summary.md" "$mode" "$(hostname)" \
    "$(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//')" "$cpu" "$rounds" \
    "$iterations" "$(git -C "$repo" rev-parse --short HEAD)" <<'PY'
import csv, statistics, sys
path, summary, mode, host, model, cpu, rounds, iterations, commit = sys.argv[1:10]
cells = {}
for row in csv.DictReader(open(path)):
    cells.setdefault((row["operation"], int(row["words"])), {4: [], 8: []})[int(row["arm"])].append(float(row["ns_per_call"]))
def fmt(v):
    return f"{statistics.median(v):.3f} [{min(v):.3f}-{max(v):.3f}]"
lines = [
    f"# Bit-backend SIMD threshold, 4 against 8 ({mode})",
    "",
    "- harness: experiments/bit-simd-threshold/compare.sh",
    "- configuration: release, gf2-core feature simd only; arm 8 default, arm 4 RUSTFLAGS=\"--cfg gf2_tuning_baked\";"
    f" {rounds} rounds alternating, {iterations} calls per cell and run",
    f"- host: {host}, {model}, core {cpu}",
    f"- commit: {commit}",
    "",
    "Median [min-max] ns per call over the rounds; ratio is median arm 8 over median arm 4, below 1 where arm 4 is slower.",
    "",
    "| operation | words | arm 8 ns | arm 4 ns | 8/4 |",
    "|---|---:|---|---|---:|",
]
slower = []
for (op, words), arms in sorted(cells.items(), key=lambda kv: (kv[0][0], kv[0][1])):
    ratio = statistics.median(arms[8]) / statistics.median(arms[4])
    lines.append(f"| {op} | {words} | {fmt(arms[8])} | {fmt(arms[4])} | {ratio:.3f} |")
    if ratio < 1:
        slower.append((op, words, ratio))
lines += ["", f"Cells where arm 4 is slower ({len(slower)} of {len(cells)}):", ""]
lines += [f"- {op} {words} words: {r:.3f}" for op, words, r in slower] or ["- none"]
text = "\n".join(lines) + "\n"
open(summary, "w").write(text)
PY
cat "$out/summary.md"
