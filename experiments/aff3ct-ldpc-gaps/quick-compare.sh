#!/usr/bin/env bash
# gf2 decoder routes against AFF3CT's LDPC decoders on identical recorded
# bundles, all with syndrome stopping. FER counts information-window frame errors.
#
# Environment: GF2_AFF3CT_ROOT names the staged AFF3CT tree (as for the AFF3CT
# arm) and GF2_LDPC_BUNDLES the directory holding the bundle directories named
# in arms.json; a run is refused where a bundle is too small to give every
# worker frames of its own. QUICK_COMPARE_CALLS sets the timed calls per run
# (default 100, the fewest a ratio needs; at batch 1 a run needs two).
# QUICK_COMPARE_AFF3CT, an extended regular expression, keeps the AFF3CT
# configurations whose "KIND SIMD PRECISION" it matches (default: all), and
# QUICK_COMPARE_CELLS the cells whose "WORKERS BATCH PINNING" it matches.
# QUICK_COMPARE_PRIOR lists raw files of earlier runs of the same executables on
# this host, separated by colons, for their error counts and call bounds.
# QUICK_COMPARE_QUALIFIED names a file of "CODE KIND SIMD PRECISION" lines, the
# AFF3CT configurations whose bounds may leave a scalar one untimed.
# QUICK_COMPARE_SCREEN names a plan of speed_screen.py. The script then times the
# plan's runs alone and writes their raw lines, without error counts or a table.
# `--errors` counts the frame errors of the plan's gf2 runs instead.
# `--verify` checks the digests of the plan's bundles instead, on the indication
# CPUs. The runs do not check them, so it belongs before and after every window.
#
# AFF3CT's frame errors on a bundle are counted once per configuration before
# the first timed run, unless a prior file has the count. `--errors` makes these
# counts on the indication CPUs and times nothing.
#
# The script builds both fast-bench executables with target-cpu=native, then
# measures on the indication CPUs, or on the full host with `--window`, the
# form of a stated result. Below the host line it prints the
# SHA-256 of both executables, AFF3CT's static library included in its arm's.
# Each executable lists the configurations of a cell with `--candidates`; the
# raw lines hold a run, an exclusion with its reason, a skipped entry with its
# bounds, or a failure for every one of them. Each code's table goes to stdout
# and target/aff3ct-ldpc-gaps/quick-compare/<UTC>.txt as soon as that code's runs
# finish, beside the raw lines. The ratio is best gf2 frames/s over best AFF3CT
# frames/s, so a value above 1 means gf2 is faster; the public default ratio
# takes gf2's default arm, and the flooding ratio restricts both sides to
# flooding decoders. No ratio is matched in error rate. comparison_readings.py
# holds the order of a cell, the bounds and the rule for skipped entries.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
cd "$repo"
kind=indicate form=() count_only= verify_only=
case ${1:-} in
    --window) kind=window form=(--window); shift ;;
    --errors) count_only=1 form=(--errors); shift ;;
    --verify) verify_only=1 form=(--verify); shift ;;
esac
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
        bash "$here/quick-compare.sh" "${form[@]}" --measure
fi

screen="${QUICK_COMPARE_SCREEN:-}"
[[ -z $verify_only || -n $screen ]] || { echo "--verify needs QUICK_COMPARE_SCREEN" >&2; exit 2; }
if [[ -n $verify_only ]]; then
    mapfile -t bundles < <(python3 "$here/speed_screen.py" bundles "$screen")
    exec "$gf2_bin" --verify "${bundles[@]/#/$GF2_LDPC_BUNDLES/}"
fi

calls="${QUICK_COMPARE_CALLS:-100}"
stamp="$(date -u +%Y%m%dT%H%M%SZ)"
out="$repo/target/aff3ct-ldpc-gaps/quick-compare"
mkdir -p "$out"
raw="$out/$stamp.jsonl"
: > "$raw"
if [[ -n $screen ]]; then
    command=run
    [[ -z $count_only ]] || command=count
    echo "host $(hostname) $mode; speed screen, $command by the plan $screen; raw lines in $raw"
    "$gf2_bin" --digests "$aff3ct_bin"
    exec python3 "$here/speed_screen.py" "$command" "$screen" "$raw" "$gf2_bin" "$aff3ct_bin" "$GF2_LDPC_BUNDLES"
fi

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
only_cells="${QUICK_COMPARE_CELLS:-}"
selected=()
for cell in "${cells[@]}"; do
    if [[ $cell =~ $only_cells ]]; then selected+=("$cell"); fi
done
((${#selected[@]})) || { echo "QUICK_COMPARE_CELLS matches no cell" >&2; exit 2; }
reason_not_selected="outside QUICK_COMPARE_AFF3CT"
readings="$here/comparison_readings.py"

# record SIDE LLRS_SHA256 CODE WORKERS BATCH PINNING CONFIGURATION excluded|failed REASON
record() {
    python3 -c 'import json, sys
side, llrs, code, workers, batch, pinning, configuration, outcome, reason = sys.argv[1:]
print(json.dumps({"side": side, "llrs_sha256": llrs, "code": code, "workers": int(workers),
                  "batch": int(batch), "pinning": pinning, "configuration": configuration, outcome: reason}))' \
        "$@" >> "$raw"
}

# Counts the bundle's frame errors of every AFF3CT configuration the selected
# cells may time and no prior file covers.
count_errors() {
    local dir=$1 llrs=$2 code=$3 batch listed wanted config reason line kind simd precision
    listed=$(for batch in $(printf '%s\n' "${selected[@]}" | cut -d ' ' -f 2 | sort -nu); do
        "$aff3ct_bin" --candidates "$code" "$batch" || exit
    done)
    wanted=$(while IFS=$'\t' read -r config reason; do
        if [[ -z $reason && $config =~ $only ]]; then printf '%s\n' "$config"; fi
    done <<< "$listed" | awk '!seen[$0]++' |
        python3 "$readings" counts "$raw" "$llrs" "$code")
    [[ -n $wanted ]] || return 0
    while read -r kind simd precision; do
        if line=$("$aff3ct_bin" --errors "$dir" "$code" "$kind" "$simd" "$precision" \
            < /dev/null 2> "$out/$stamp.stderr"); then
            printf '{"side":"aff3ct","count":%s}\n' "$line" >> "$raw"
            continue
        fi
        reason=$(tail -n 1 "$out/$stamp.stderr")
        printf 'aff3ct %s: %s\n' "$kind $simd $precision" "$reason" >&2
        python3 -c 'import json, sys
code, configuration, reason = sys.argv[1:]
print(json.dumps({"side": "aff3ct", "code": code, "configuration": configuration,
                  "uncounted": reason}))' "$code" "$kind $simd $precision" "$reason" >> "$raw"
    done <<< "$wanted"
}

# Times both sides' configurations of one cell in the cell's order.
run_cell() {
    local dir=$1 llrs=$2 code=$3 workers=$4 batch=$5 pinning=$6
    local side executable filter listed config reason line kind simd precision order
    local -a runs=()
    for side in gf2 aff3ct; do
        executable=$gf2_bin filter=
        [[ $side == aff3ct ]] && executable=$aff3ct_bin filter=$only
        listed=$("$executable" --candidates "$code" "$batch")
        while IFS=$'\t' read -r config reason; do
            [[ -z $reason && ! $config =~ $filter ]] && reason=$reason_not_selected
            if [[ -z $reason ]]; then
                runs+=("$side $config")
            else
                record "$side" "$llrs" "$code" "$workers" "$batch" "$pinning" "$config" excluded "$reason"
            fi
        done <<< "$listed"
    done
    listed=$(printf '%s\n' "${runs[@]}" |
        python3 "$readings" cell "$raw" "$llrs" "$code" "$workers" "$batch" "$pinning")
    mapfile -t runs <<< "$listed"
    for order in "${!runs[@]}"; do
        read -r side kind simd precision <<< "${runs[order]}"
        executable=$gf2_bin
        [[ $side == aff3ct ]] && executable=$aff3ct_bin
        if line=$("$executable" "$dir" "$code" "$kind" "$simd" "$precision" \
            "$workers" "$batch" "$calls" "$pinning" \
            < /dev/null 2> "$out/$stamp.stderr"); then
            printf '{"side":"%s","order":%d,"run":%s}\n' "$side" "$order" "$line" >> "$raw"
            continue
        fi
        reason=$(tail -n 1 "$out/$stamp.stderr")
        printf '%s %s: %s\n' "$side" "$kind $simd $precision" "$reason" >&2
        record "$side" "$llrs" "$code" "$workers" "$batch" "$pinning" "$kind $simd $precision" \
            failed "$reason"
    done
}

{
    echo "host $(hostname) $mode; FER = frames with an information-bit error over the decoded frames;"
    echo "CPU affinity in pinned worker order $cpus"
    echo "gf2 called from the harness's own threads, outside every Rayon pool"
    echo "ratio = best gf2 frames/s / best AFF3CT frames/s;"
    echo "public default ratio = the same for gf2's default arm; flooding ratio = over flooding decoders only"
    echo "a route marked * is the public default's route for the code, batch and worker count"
    echo "AFF3CT configurations: ${only:-all}; cells: ${only_cells:-all}; timed calls: $calls"
    echo "earlier raw files: ${QUICK_COMPARE_PRIOR:-none}; qualified list: ${QUICK_COMPARE_QUALIFIED:-none}"
    if [[ -n ${QUICK_COMPARE_PRIOR:-} && -n ${QUICK_COMPARE_QUALIFIED:-} ]]; then
        echo "scalar AFF3CT configurations at a batch above 8 or with several workers may be skipped" \
            "on their one-worker bound at batch 8, times the workers, times 2"
    fi
    "$gf2_bin" --digests "$aff3ct_bin"
    arm_codes | while read -r bundle code; do
        dir="$GF2_LDPC_BUNDLES/$bundle"
        llrs=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["llrs_sha256"])' \
            "$dir/manifest.json")
        count_errors "$dir" "$llrs" "$code"
        [[ -z $count_only ]] || continue
        for cell in "${selected[@]}"; do
            read -r workers batch pinning <<< "$cell"
            run_cell "$dir" "$llrs" "$code" "$workers" "$batch" "$pinning"
        done
        python3 "$here/quick-compare-table.py" "$raw" "$code"
    done
} | tee "$out/$stamp.txt"
rm -f "${out:?}/${stamp:?}.stderr"
