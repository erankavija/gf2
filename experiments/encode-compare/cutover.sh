#!/usr/bin/env bash
# The pre-cutover revision, the current build (HEAD) and the external
# baselines on W1 batch encoding and W2 generator materialization
# (@/issue/fd9d5416, @/issue/f3789cc4), one table per run. The pre-cutover
# arm times W1 only and reports W2 as skipped (@/issue/027ce155).
#
# GF2_SRSRAN_ROOT, GF2_AFF3CT_ROOT, GF2_BCHLIB_ROOT and GF2_M4RI_ROOT
# name staged comparators. CUTOVER_PRE_REVISION names the pre-cutover
# revision (default da47ec768, the epic's @/issue/ae03bcd0); it must resolve
# to a commit of this repository. CUTOVER_ROUNDS (default 5),
# CUTOVER_CELLS and CUTOVER_CALL_BUDGET_S (default 10) configure the run.
# Both revisions are extracted with `git archive` under target/ and built
# with their own adapter: cutover/pre.rs over the legacy encoder API and
# src/cutover/current.rs over the current one. The gf2 arm is an example of
# gf2-coding, whose dev-dependencies enable `test-support`: `drop_test_support`
# takes the feature from each tree's manifests, timed_build.py refuses a build
# that still resolves it, a run refuses an arm without a matching build record,
# and the table header states the resolved features. All builds use
# target-cpu=native. `cutover.sh --window [--build|--measure]` pins every arm
# through bench-pin.sh and reports a window result, which needs a quiet host
# the caller arranges; without `--window` a run pins CUTOVER_CORES (default
# indication group) and reports an indication. `--build` builds
# every arm, prints the binary digests and exits; `--measure` runs a prior
# build without building, so a measurement starts no compiler. Rounds rotate the
# pre, current and external arms. Tables, raw rounds and binary digests go
# under target/encode-compare/cutover/<UTC>/. The script exits 1 when an
# arm's output differs from the current revision's on a cell.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
kind=indicate
if [[ "${1:-}" == --window ]]; then
    kind=window
    shift
fi
source "$repo/experiments/common/comparison.sh" "$kind"
cd "$repo"
: "${GF2_SRSRAN_ROOT:?GF2_SRSRAN_ROOT must name the staged srsRAN tree}"
: "${GF2_AFF3CT_ROOT:?GF2_AFF3CT_ROOT must name the staged AFF3CT tree}"
: "${GF2_BCHLIB_ROOT:?GF2_BCHLIB_ROOT must name the staged bchlib tree}"
: "${GF2_M4RI_ROOT:?GF2_M4RI_ROOT must name the M4RI install prefix}"
export GF2_SRSRAN_ROOT GF2_AFF3CT_ROOT GF2_BCHLIB_ROOT GF2_M4RI_ROOT

pre=$(git rev-parse --verify "${CUTOVER_PRE_REVISION:-da47ec768}^{commit}")
current=$(git rev-parse --verify "HEAD^{commit}")
work="$repo/target/encode-compare/cutover"
external="$here/external/target/release/encode-compare"

# The directory of d37_build.py, which holds `drop_test_support`.
tools=$(dirname "$repo/$(python3 "$repo/$(git ls-files -- ':(glob)**/repository_files.py')" file d37_build.py)")

arm_binary() {
    echo "$work/trees/$1/target/release/examples/bch_cutover"
}

# Extracts revision $1 once and builds its example over adapter $2.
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
    python3 -B -c 'import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import d37_build
d37_build.drop_test_support(Path(sys.argv[2]))' "$tools" "$tree"
    (cd "$tree" && RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 CARGO_TARGET_DIR="$tree/target" \
        python3 -B "$repo/experiments/common/timed_build.py" --quiet \
        -p gf2-coding --example bch_cutover)
}

if [[ "${1:-}" != --measure ]]; then
    build_revision "$pre" "$here/cutover/pre.rs"
    build_revision "$current" "$here/src/cutover/current.rs"
    RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 \
        cargo build --locked --release --quiet \
        --manifest-path "$here/external/Cargo.toml"
    if [[ "${1:-}" == --build ]]; then
        "$external" --digests "$(arm_binary "$pre")" "$(arm_binary "$current")" \
            "$GF2_AFF3CT_ROOT/build/lib/libaff3ct-4.7.0.a" "$GF2_M4RI_ROOT/lib/libm4ri.so"
        exit 0
    fi
fi

features=$(python3 -B "$repo/experiments/common/accepted_builds.py" \
    "$(arm_binary "$pre")" "$(arm_binary "$current")")

if [[ $mode == indication ]]; then
    cores=${CUTOVER_CORES:-$(python3 "$repo/experiments/common/bench_topology.py" indication)}
    pin=(taskset -c "$cores")
else
    pin=("$repo/$(python3 "$repo/$(git ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)")
    cores=$("${pin[@]}" printenv GF2_CCX1_CPUS)
fi
run="$work/$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$run"
raw="$run/rounds.tsv"
: >"$raw"
arms=(pre current external)
rounds=${CUTOVER_ROUNDS:-5}
for ((round = 1; round <= rounds; round++)); do
    for ((slot = 0; slot < ${#arms[@]}; slot++)); do
        arm=${arms[$(((slot + round - 1) % ${#arms[@]}))]}
        case $arm in
            pre) CUTOVER_REVISION=${pre:0:9} "${pin[@]}" "$(arm_binary "$pre")" round "$round" ;;
            current) CUTOVER_REVISION=${current:0:9} "${pin[@]}" "$(arm_binary "$current")" round "$round" ;;
            external) "${pin[@]}" "$external" cutover round "$round" ;;
        esac >>"$raw"
    done
done

{
    echo "# host: $(hostname) $mode ($(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //'))"
    echo "# $mode, cores $cores"
    echo "# gf2 called from the main thread, outside every Rayon pool"
    echo "# pre-cutover ${pre:0:9}, current ${current:0:9}; $rounds interleaved rounds;" \
        "call budget ${CUTOVER_CALL_BUDGET_S:-10} s; harness experiments/encode-compare/cutover.sh"
    "$external" --digests "$(arm_binary "$pre")" "$(arm_binary "$current")" \
        "$GF2_AFF3CT_ROOT/build/lib/libaff3ct-4.7.0.a" "$GF2_M4RI_ROOT/lib/libm4ri.so" |
        sed 's/^/# /'
    sed 's/^/# /' <<<"$features"

    python3 -B "$here/cutover/summarize.py" "$raw"
} | tee "$run/table.md"
