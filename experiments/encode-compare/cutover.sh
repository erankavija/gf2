#!/usr/bin/env bash
# Current BCH batch encoding and generator materialization versus external
# baselines (@/issue/9a1b24fc), one table per run.
#
# GF2_SRSRAN_ROOT, GF2_AFF3CT_ROOT, GF2_BCHLIB_ROOT and GF2_M4RI_ROOT
# name staged comparators. CUTOVER_ROUNDS (default 5), CUTOVER_CELLS and
# CUTOVER_CALL_BUDGET_S (default 10) configure the run. The committed current
# sources are extracted under target/ and built with the current adapter.
# All builds use target-cpu=native. Benchmark windows use the host lock;
# other runs pin CUTOVER_CORES (default 2-5) and report an indication.
# Rounds rotate the current and external arms. Tables, raw rounds and binary
# digests go under target/encode-compare/cutover/<UTC>/.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"
cd "$repo"
: "${GF2_SRSRAN_ROOT:?GF2_SRSRAN_ROOT must name the staged srsRAN tree}"
: "${GF2_AFF3CT_ROOT:?GF2_AFF3CT_ROOT must name the staged AFF3CT tree}"
: "${GF2_BCHLIB_ROOT:?GF2_BCHLIB_ROOT must name the staged bchlib tree}"
: "${GF2_M4RI_ROOT:?GF2_M4RI_ROOT must name the M4RI install prefix}"
export GF2_SRSRAN_ROOT GF2_AFF3CT_ROOT GF2_BCHLIB_ROOT GF2_M4RI_ROOT

current=$(git rev-parse --verify "HEAD^{commit}")
work="$repo/target/encode-compare/cutover"
external="$here/external/target/release/encode-compare"
mode=indication
[[ "${GF2_BENCH_WINDOW:-}" == 1 ]] && mode=window

arm_binary() {
    echo "$work/trees/$1/target/release/examples/bch_cutover"
}

# Extracts the current committed sources once and builds their adapter.
build_revision() {
    local revision=$1 adapter=$2 tree="$work/trees/$1"
    if [[ ! -e "$tree/.extracted" ]]; then
        rm -rf "$tree"
        mkdir -p "$tree"
        git -C "$repo" archive "$revision" | tar -x -C "$tree"
        touch "$tree/.extracted"
    fi
    local example="$tree/crates/gf2-coding/examples/bch_cutover"
    mkdir -p "$example"
    cp "$here/cutover/main.rs" "$example/main.rs"
    cp "$here/src/cutover/harness.rs" "$example/harness.rs"
    cp "$adapter" "$example/api.rs"
    (cd "$tree" && RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 \
        cargo build --locked --release --quiet \
        -p gf2-coding --example bch_cutover)
}

if [[ "${1:-}" != --measure ]]; then
    build_revision "$current" "$here/src/cutover/current.rs"
    RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 \
        cargo build --locked --release --quiet \
        --manifest-path "$here/external/Cargo.toml"
    if [[ $mode == window ]]; then
        exec "$flock" bash "$here/cutover.sh" --measure
    fi
fi

pin=()
[[ $mode == indication ]] && pin=(taskset -c "${CUTOVER_CORES:-2-5}")
run="$work/$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$run"
raw="$run/rounds.tsv"
: >"$raw"
arms=(current external)
rounds=${CUTOVER_ROUNDS:-5}
for ((round = 1; round <= rounds; round++)); do
    for ((slot = 0; slot < ${#arms[@]}; slot++)); do
        arm=${arms[$(((slot + round - 1) % ${#arms[@]}))]}
        case $arm in
            current) CUTOVER_REVISION=${current:0:9} "${pin[@]}" "$(arm_binary "$current")" round "$round" ;;
            external) "${pin[@]}" "$external" cutover round "$round" ;;
        esac >>"$raw"
    done
done

{
    echo "# host: $(hostname) ($(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //'))"
    if [[ $mode == window ]]; then
        echo "# benchmark window, cores ${GF2_CCX1_CPUS:-6-11}"
    else
        echo "# indication, cores ${CUTOVER_CORES:-2-5}"
    fi
    echo "# current ${current:0:9}; $rounds interleaved rounds;" \
        "call budget ${CUTOVER_CALL_BUDGET_S:-10} s; harness experiments/encode-compare/cutover.sh"
    "$external" --digests "$(arm_binary "$current")" \
        "$GF2_AFF3CT_ROOT/build/lib/libaff3ct-4.7.0.a" "$GF2_M4RI_ROOT/lib/libm4ri.so" |
        sed 's/^/# /'

    python3 -B "$here/cutover/summarize.py" "$raw"
} | tee "$run/table.md"
