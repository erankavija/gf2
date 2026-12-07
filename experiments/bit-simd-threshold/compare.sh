#!/usr/bin/env bash
# Bit-backend operations at 3 to 8 words on the scalar kernels against the
# SIMD kernels (@/issue/06ed1a14).
#
# One release build, with only the `simd` feature, runs both arms. Arm scalar
# runs every cell on the scalar backend and arm simd on the detected SIMD
# backend, whatever the library's routing selects; the README states how each
# cell reaches its kernel. The binary's `check <arm>` refuses unless every cell
# of the arm runs that arm's kernel, and the script refuses on a failed check.
# The 42 cells (six word counts, six bit operations and
# `resolve_xor_sources`) run on one pinned core with the arms alternating in
# ABBA order over BIT_SIMD_ROUNDS rounds (even, default 8), each run
# BIT_SIMD_ITERATIONS calls per cell (default 20000000, rounded up to whole
# laps of the binary's bank count). The CPU is BIT_SIMD_CPU, one core number
# (default 8). Rounds and iterations are positive integers.
#
# Inside a benchmark window (GF2_BENCH_WINDOW=1) the measurement runs under
# ccx1-bench-flock.sh and is labelled a window result; `--measure` is that
# wrapper's inner entry and refuses elsewhere. Outside a window the script
# measures unlocked and labels the output an indication. --dry-run is two
# rounds of 100000 calls per cell, an indication of the harness only, and
# refuses inside a window; its default output directory is its own.
#
# Output goes to $BIT_SIMD_OUT (default target/bit-simd-threshold), which
# resolves outside the tracked tree or to an ignored path. cells.csv there is
# append-only: a rerun resumes at the first arm and round without rows and
# refuses a directory whose rows came from another executable, configuration,
# seeds, mode, host or CPU model (the identity column) or hold an incomplete
# block of rows. A block is appended in one write once complete. summary.md covers every completed round and
# records harness, configuration, executable digest, fixture seeds, host
# model and commit.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
cd "$repo"
cpu="${BIT_SIMD_CPU:-8}"
rounds="${BIT_SIMD_ROUNDS:-8}"
iterations="${BIT_SIMD_ITERATIONS:-20000000}"
default_out="$repo/target/bit-simd-threshold"
if [[ "${1:-}" == --dry-run ]]; then
    if [[ "${GF2_BENCH_WINDOW:-}" == 1 ]]; then
        echo "bit-simd-threshold: --dry-run refuses inside a benchmark window" >&2
        exit 64
    fi
    default_out="$repo/target/bit-simd-threshold-dry-run"
    rounds=2
    iterations=100000
    shift
fi
if [[ ! "$cpu" =~ ^(0|[1-9][0-9]*)$ ]]; then
    echo "bit-simd-threshold: cpu must be one core number, got '$cpu'" >&2
    exit 64
fi
for name in rounds iterations; do
    if [[ ! "${!name}" =~ ^[1-9][0-9]*$ ]]; then
        echo "bit-simd-threshold: $name must be a positive integer, got '${!name}'" >&2
        exit 64
    fi
done
if ((rounds % 2)); then
    echo "bit-simd-threshold: rounds must be even for balanced ABBA order, got $rounds" >&2
    exit 64
fi
out=$(realpath -m -- "${BIT_SIMD_OUT:-$default_out}")
if [[ "$out" == "$repo" || "$out" == "$repo"/* ]] && ! git check-ignore -q -- "$out"; then
    echo "bit-simd-threshold: output $out lies in the tracked tree and is not ignored" >&2
    exit 64
fi
mode=indication
[[ "${GF2_BENCH_WINDOW:-}" == 1 ]] && mode=window

if [[ "${1:-}" == --measure ]]; then
    if [[ "${BIT_SIMD_UNDER_FLOCK:-}" != 1 || $mode != window ]]; then
        echo "bit-simd-threshold: --measure runs only under ccx1-bench-flock.sh in a benchmark window" >&2
        exit 3
    fi
else
    mkdir -p "$out"
    CARGO_TARGET_DIR="$out/target" cargo build --locked --release --quiet -p bit-simd-threshold
    for arm in scalar simd; do
        "$out/target/release/bit-simd-threshold" check "$arm" >/dev/null || {
            echo "bit-simd-threshold: arm $arm does not run its own kernel on every cell" >&2
            exit 1
        }
    done
    if [[ $mode == window ]]; then
        flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"
        exec "$flock" env BIT_SIMD_UNDER_FLOCK=1 BIT_SIMD_CPU="$cpu" BIT_SIMD_ROUNDS="$rounds" \
            BIT_SIMD_ITERATIONS="$iterations" BIT_SIMD_OUT="$out" bash "$here/compare.sh" --measure
    fi
fi

bin="$out/target/release/bit-simd-threshold"
seeds=$("$bin" seeds) || { echo "bit-simd-threshold: the seeds subcommand failed" >&2; exit 1; }
[[ -n "$seeds" ]] || { echo "bit-simd-threshold: the seeds subcommand printed nothing" >&2; exit 1; }
sha=$(sha256sum "$bin" | cut -d' ' -f1)
host=$(hostname)
model=$(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//')
identity=$(printf '%s|%s|%s|%s|%s|%s|%s' "$sha" "$cpu" "$iterations" "$seeds" "$mode" "$host" "$model" |
    sha256sum | cut -c1-16)

csv="$out/cells.csv"
header="arm,round,operation,words,route,calls,ns_per_call,identity"
if [[ -s "$csv" ]]; then
    [[ "$(head -n1 "$csv")" == "$header" ]] || { echo "bit-simd-threshold: $csv has another format" >&2; exit 1; }
    if tail -n +2 "$csv" | awk -F, -v id="$identity" '$8 != id { bad = 1 } END { exit !bad }'; then
        echo "bit-simd-threshold: $csv holds rows of another run (executable, cpu, iterations, seeds, mode, host or cpu model differ); use a new BIT_SIMD_OUT" >&2
        exit 1
    fi
    if [[ -n "$(tail -c1 "$csv")" ]]; then
        echo "bit-simd-threshold: $csv ends in a partial row" >&2
        exit 1
    fi
    incomplete=$(tail -n +2 "$csv" | awk -F, '{ n[$1 "," $2]++ } END { for (k in n) if (n[k] != 42) printf "arm,round %s has %d of 42 rows; ", k, n[k] }')
    if [[ -n "$incomplete" ]]; then
        echo "bit-simd-threshold: $csv holds an incomplete block: $incomplete" >&2
        exit 1
    fi
else
    echo "$header" >"$csv"
fi
for round in $(seq 1 "$rounds"); do
    if ((round % 2)); then order=(scalar simd); else order=(simd scalar); fi
    for arm in "${order[@]}"; do
        if tail -n +2 "$csv" | awk -F, -v a="$arm" -v r="$round" '$1 == a && $2 == r { found = 1 } END { exit !found }'; then
            continue
        fi
        part=$(mktemp "$out/part.XXXXXX")
        taskset -c "$cpu" "$bin" measure "$arm" "$round" "$iterations" >"$part"
        tail -n +2 "$part" | sed "s/\$/,$identity/" >"$part.rows"
        if [[ "$(wc -l <"$part.rows")" != 42 ]]; then
            echo "bit-simd-threshold: arm $arm round $round produced an incomplete block" >&2
            exit 1
        fi
        cat "$part.rows" >>"$csv"
        rm -f "$part" "$part.rows"
    done
done

python3 -I - "$csv" "$out/summary.md" "$mode" "$host" \
    "$model" "$cpu" \
    "$(git -C "$repo" rev-parse --short HEAD)" "$seeds" "$sha" <<'PY'
import csv, statistics, sys
path, summary, mode, host, model, cpu, commit, seeds, sha = sys.argv[1:10]
rows = list(csv.DictReader(open(path)))
if len({r["identity"] for r in rows}) != 1:
    sys.exit("cells.csv mixes runs of different identity")
cells_per_arm = {}
for r in rows:
    cells_per_arm[(r["arm"], int(r["round"]))] = cells_per_arm.get((r["arm"], int(r["round"])), 0) + 1
done = sorted(rd for rd in {k[1] for k in cells_per_arm} if cells_per_arm.get(("scalar", rd)) == cells_per_arm.get(("simd", rd)) == 42)
if not done:
    sys.exit("no completed round")
cells = {}
for row in rows:
    if int(row["round"]) not in done:
        continue
    cell = cells.setdefault((row["operation"], int(row["words"])), {"scalar": [], "simd": [], "route": {}, "calls": set()})
    cell[row["arm"]].append(float(row["ns_per_call"]))
    cell["route"][row["arm"]] = row["route"]
    cell["calls"].add(int(row["calls"]))
calls = sorted({c for cell in cells.values() for c in cell["calls"]})
def fmt(v):
    return f"{statistics.median(v):.3f} [{min(v):.3f}-{max(v):.3f}]"
lines = [
    f"# Bit-backend SIMD threshold, scalar against SIMD kernels ({mode})",
    "",
    "- harness: experiments/bit-simd-threshold/compare.sh",
    "- configuration: release, gf2-core feature simd only; arm scalar runs every cell on the scalar kernels, arm simd on the SIMD kernels;"
    f" {len(done)} completed rounds in ABBA order{'' if len(done) % 2 == 0 else ' (odd count, unbalanced)'},"
    f" {', '.join(map(str, calls))} calls timed per cell and run, destination banks refreshed every lap",
    f"- executable sha256: {sha}",
    f"- fixture seeds: {seeds}",
    f"- host: {host}, {model}, core {cpu}",
    f"- commit: {commit}",
    "",
    "Median [min-max] ns per call over the rounds; ratio is median scalar over median SIMD, below 1 where SIMD is slower.",
    "",
    "| operation | words | kernel scalar/simd | scalar ns | simd ns | scalar/simd |",
    "|---|---:|---|---|---|---:|",
]
slower = []
for (op, words), arms in sorted(cells.items(), key=lambda kv: (kv[0][0], kv[0][1])):
    ratio = statistics.median(arms["scalar"]) / statistics.median(arms["simd"])
    lines.append(f"| {op} | {words} | {arms['route']['scalar']}/{arms['route']['simd']} | {fmt(arms['scalar'])} | {fmt(arms['simd'])} | {ratio:.3f} |")
    if ratio < 1:
        slower.append((op, words, ratio))
if not all(arms["route"]["simd"] != "scalar" for arms in cells.values()):
    sys.exit("arm simd runs a scalar kernel")
lines += ["", f"Cells where SIMD is slower ({len(slower)} of {len(cells)}):", ""]
lines += [f"- {op} {words} words: {r:.3f}" for op, words, r in slower] or ["- none"]
open(summary, "w").write("\n".join(lines) + "\n")
PY
cat "$out/summary.md"
