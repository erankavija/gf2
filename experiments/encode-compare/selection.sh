#!/usr/bin/env bash
# Pinned BCH baseline selection (@/issue/9b8ba003). Build outside the lock;
# window measurement uses the same host wrapper as cutover.sh. Other runs
# are indications on a few pinned cores. SELECTION_RUN_DIR resumes a run.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
cd "$repo"
: "${GF2_SRSRAN_ROOT:?GF2_SRSRAN_ROOT must name the staged srsRAN tree}"
: "${GF2_AFF3CT_ROOT:?GF2_AFF3CT_ROOT must name the staged AFF3CT tree}"
: "${GF2_BCHLIB_ROOT:?GF2_BCHLIB_ROOT must name the staged bchlib tree}"
: "${GF2_M4RI_ROOT:?GF2_M4RI_ROOT must name the M4RI install prefix}"
: "${GF2_ITPP_ROOT:?GF2_ITPP_ROOT must name the IT++ 4.3.1 install prefix}"
export GF2_SRSRAN_ROOT GF2_AFF3CT_ROOT GF2_BCHLIB_ROOT GF2_M4RI_ROOT GF2_ITPP_ROOT
export RAYON_NUM_THREADS=1 OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 MKL_NUM_THREADS=1

mode=indication
[[ "${GF2_BENCH_WINDOW:-}" == 1 ]] && mode=window
export SELECTION_RUN_DIR="${SELECTION_RUN_DIR:-$repo/target/encode-compare/selection/$mode}"
binary="$here/external/target/release/encode-compare"

if [[ "${1:-}" != --measure ]]; then
    RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 \
        cargo build --release --manifest-path "$here/external/Cargo.toml" --bin encode-compare
    if [[ $mode == window ]]; then
        flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"
        exec "$flock" bash "$here/selection.sh" --measure
    fi
fi

pin=()
[[ $mode == indication ]] && pin=(taskset -c "${SELECTION_CORES:-2-5}")
exec "${pin[@]}" "$binary" selection "$SELECTION_RUN_DIR"
