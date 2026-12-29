#!/usr/bin/env bash
# gf2 decoder routes against AFF3CT's LDPC decoders on identical recorded
# bundles, all with syndrome stopping. FER counts information-window frame errors.
#
# Environment: GF2_AFF3CT_ROOT names the staged AFF3CT tree (as for the AFF3CT
# arm) and GF2_LDPC_BUNDLES the directory holding the bundle directories named
# in arms.json. QUICK_COMPARE_CALLS sets the timed calls per run (default 30).
# QUICK_COMPARE_AFF3CT, an extended regular expression, keeps the AFF3CT
# configurations whose "KIND SIMD PRECISION" it matches (default: all).
#
# The script builds both fast-bench executables with target-cpu=native, then
# measures on the indication CPUs, or on the full host with `--window`, the
# form of a stated result. Below the host line it prints the
# SHA-256 of both executables, AFF3CT's static library included in its arm's.
# Each executable lists the configurations of a cell with `--candidates`; the
# raw lines hold a run, an exclusion with its reason, or a failure for every one
# of them. Each code's table goes to stdout and
# target/aff3ct-ldpc-gaps/quick-compare/<UTC>.txt as soon as that code's runs
# finish, beside the raw lines. The ratio is best gf2 frames/s over best AFF3CT
# frames/s, so a value above 1 means gf2 is faster; the public default ratio
# takes gf2's default arm, and the flooding ratio restricts both sides to
# flooding decoders. No ratio is matched in error rate.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
cd "$repo"
kind=indicate window=()
if [[ "${1:-}" == --window ]]; then kind=window window=(--window); shift; fi
source "$repo/experiments/common/comparison.sh" "$kind"
: "${GF2_AFF3CT_ROOT:?GF2_AFF3CT_ROOT must name the staged AFF3CT tree}"
: "${GF2_LDPC_BUNDLES:?GF2_LDPC_BUNDLES must name the directory of bundle directories}"
export GF2_AFF3CT_ROOT GF2_LDPC_BUNDLES

target_dir() {
    cargo metadata --format-version 1 --no-deps --offline --manifest-path "$1" |
        python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'
}
gf2_bin="$(target_dir Cargo.toml)/release/gf2-fast-bench"
aff3ct_manifest="$here/aff3ct/Cargo.toml"
aff3ct_bin="$(target_dir "$aff3ct_manifest")/release/aff3ct-fast-bench"

if [[ "${1:-}" != --measure ]]; then
    export RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0
    cargo build --locked --release -p aff3ct-ldpc-gaps --bin gf2-fast-bench
    # The adapter's build script needs the compiler's dependency file, which an
    # sccache hit does not write.
    SCCACHE_RECACHE=1 cargo build --locked --release \
        --manifest-path "$aff3ct_manifest" --bin aff3ct-fast-bench
    comparison_exec "$repo" full \
        bash "$here/quick-compare.sh" "${window[@]}" --measure
fi

calls="${QUICK_COMPARE_CALLS:-30}"
stamp="$(date -u +%Y%m%dT%H%M%SZ)"
out="$repo/target/aff3ct-ldpc-gaps/quick-compare"
mkdir -p "$out"
raw="$out/$stamp.jsonl"
: > "$raw"

# One "<bundle directory> <code name>" line per arms.json code entry.
arm_codes() {
    python3 -c 'import json, sys
for arm in json.load(open(sys.argv[1]))["codes"].values():
    print(arm["bundle"], arm["code"])' "$here/arms.json"
}

# "workers batch pinning"; pinned workers take one CPU of every physical core
# before any SMT sibling, and the unpinned cells show what pinning costs or gains.
plan=$(python3 "$repo/experiments/common/bench_topology.py" ldpc)
mapfile -t cells <<< "$plan"
cpus=${cells[0]}
cells=("${cells[@]:1}")

only="${QUICK_COMPARE_AFF3CT:-}"
reason_not_selected="outside QUICK_COMPARE_AFF3CT"

# Runs, or records the exclusion of, every configuration of one cell that the
# executable of `side` lists.
run_side() {
    local side=$1 executable=$2 filter=$3 dir=$4 code=$5 workers=$6 batch=$7 pinning=$8
    local listed config reason line kind simd precision outcome
    listed=$("$executable" --candidates "$code" "$batch")
    while IFS=$'\t' read -r config reason; do
        [[ -z $reason && ! $config =~ $filter ]] && reason=$reason_not_selected
        outcome=excluded
        if [[ -z $reason ]]; then
            read -r kind simd precision <<< "$config"
            if line=$("$executable" "$dir" "$code" "$kind" "$simd" "$precision" \
                "$workers" "$batch" "$calls" "$pinning" < /dev/null 2> "$out/$stamp.stderr"); then
                printf '{"side":"%s","run":%s}\n' "$side" "$line" >> "$raw"
                continue
            fi
            outcome=failed reason=$(tail -n 1 "$out/$stamp.stderr")
            printf '%s %s: %s\n' "$side" "$config" "$reason" >&2
        fi
        python3 -c 'import json, sys
side, code, workers, batch, pinning, configuration, outcome, reason = sys.argv[1:]
print(json.dumps({"side": side, "code": code, "workers": int(workers), "batch": int(batch),
                  "pinning": pinning, "configuration": configuration, outcome: reason}))' \
            "$side" "$code" "$workers" "$batch" "$pinning" "$config" "$outcome" "$reason" >> "$raw"
    done <<< "$listed"
}

{
    echo "host $(hostname) $mode; FER = frames with an information-bit error over the decoded frames;"
    echo "CPU affinity in pinned worker order $cpus"
    echo "gf2 called from the harness's own threads, outside every Rayon pool"
    echo "ratio = best gf2 frames/s / best AFF3CT frames/s;"
    echo "public default ratio = the same for gf2's default arm; flooding ratio = over flooding decoders only"
    echo "a route marked * is the public default's route for the code, batch and worker count"
    echo "AFF3CT configurations: ${only:-all}"
    "$gf2_bin" --digests "$aff3ct_bin"
    arm_codes | while read -r bundle code; do
        dir="$GF2_LDPC_BUNDLES/$bundle"
        for cell in "${cells[@]}"; do
            read -r workers batch pinning <<< "$cell"
            run_side gf2 "$gf2_bin" "" "$dir" "$code" "$workers" "$batch" "$pinning"
            run_side aff3ct "$aff3ct_bin" "$only" "$dir" "$code" "$workers" "$batch" "$pinning"
        done
        python3 "$here/quick-compare-table.py" "$raw" "$code"
    done
} | tee "$out/$stamp.txt"
rm -f "${out:?}/${stamp:?}.stderr"
