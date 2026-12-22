#!/usr/bin/env bash
# Complete-call comparison of fixed waves and immediate refill of
# @/issue/f768c925: builds it, then runs or resumes its stated configuration
# pinned through bench-pin.sh. A stated result needs a quiet host, which the
# caller arranges. GF2_LDPC_BUNDLES names the directory of the recorded bundle
# directories; the argument names the output directory, outside the tracked
# tree.
set -euo pipefail
out=${1:?usage: refill-cost.sh OUT_DIR}
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"
: "${GF2_LDPC_BUNDLES:?names the directory of the recorded bundle directories}"
pin="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)"
cargo build --locked --release -p aff3ct-ldpc-gaps --bin refill-cost
exe="${CARGO_TARGET_DIR:-target}/release/refill-cost"
sha256sum "$exe"
exec "$pin" "$exe" --window "$out"
