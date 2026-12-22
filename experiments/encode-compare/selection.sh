#!/usr/bin/env bash
# Pinned BCH baseline selection (@/issue/9b8ba003).
#   selection.sh [--window] [--measure]
# `--window` measures the full contract pinned through bench-pin.sh, as
# cutover.sh does, and records a window result, which needs a quiet host the
# caller arranges. Other runs are indications on a few pinned cores.
# `--measure` runs an already built binary. SELECTION_RUN_DIR resumes a run.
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
if [[ "${1:-}" == --window ]]; then
    mode=window
    shift
fi
export SELECTION_RUN_DIR="${SELECTION_RUN_DIR:-$repo/target/encode-compare/selection/$mode}"
binary="$here/external/target/release/encode-compare"

if [[ "${1:-}" != --measure ]]; then
    RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 \
        cargo build --release --manifest-path "$here/external/Cargo.toml" --bin encode-compare
fi

if [[ $mode == window ]]; then
    pin=("$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)")
else
    pin=(taskset -c "${SELECTION_CORES:-2-5}")
fi
exec "${pin[@]}" "$binary" selection "$mode" "$SELECTION_RUN_DIR"
