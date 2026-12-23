#!/usr/bin/env bash
# Encoder throughput against the reference implementations, one table per run:
#   compare.sh nr [--window]    gf2 / srsRAN / AFF3CT NR rate-matched LDPC encoding
#   compare.sh bch [--window]   gf2 / bchlib DVB-T2 BCH encoding at batch 1 and 256
#
# Environment: GF2_SRSRAN_ROOT, GF2_AFF3CT_ROOT and GF2_BCHLIB_ROOT name the
# staged source trees (AFF3CT with its built static library); the one binary
# links all three. ENCODE_COMPARE_WORKERS lists the NR worker counts.
# Defaults are one worker and one per available physical core.
#
# The script builds the comparison binary with target-cpu=native, then re-runs
# itself on a few CPUs as an indication or, with `--window`, on the full host
# as a window result, which needs a quiet host the caller arranges. The table goes to stdout and to
# target/encode-compare/<suite>-<UTC>.md, below the SHA-256 of the binary,
# which links the comparators statically, and of AFF3CT's static library.
set -euo pipefail

suite="${1:?usage: compare.sh nr|bch [--window]}"
shift
kind=indicate window=()
if [[ "${1:-}" == --window ]]; then
    kind=window window=(--window)
    shift
fi
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
source "$repo/experiments/common/comparison.sh" "$kind"
cd "$repo"
: "${GF2_SRSRAN_ROOT:?GF2_SRSRAN_ROOT must name the staged srsRAN tree}"
: "${GF2_AFF3CT_ROOT:?GF2_AFF3CT_ROOT must name the staged AFF3CT tree}"
: "${GF2_BCHLIB_ROOT:?GF2_BCHLIB_ROOT must name the staged bchlib tree}"
export GF2_SRSRAN_ROOT GF2_AFF3CT_ROOT GF2_BCHLIB_ROOT

manifest="$here/external/Cargo.toml"
bin="$here/external/target/release/encode-compare"

if [[ "${1:-}" != --measure ]]; then
    RUSTFLAGS="-C target-cpu=native" CARGO_INCREMENTAL=0 \
        cargo build --locked --release --manifest-path "$manifest"
    comparison_exec "$repo" full \
        bash "$here/compare.sh" "$suite" "${window[@]}" --measure
fi

out="$repo/target/encode-compare"
mkdir -p "$out"
{
    "$bin" --digests "$GF2_AFF3CT_ROOT/build/lib/libaff3ct-4.7.0.a"
    "$bin" "$suite" | sed -e "/^# host:/s/$/ $mode/" \
        -e "/^# host:/a # gf2 called from the harness's own threads, outside every Rayon pool"
} | tee "$out/$suite-$(date -u +%Y%m%dT%H%M%SZ).md"
