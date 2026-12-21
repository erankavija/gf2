#!/usr/bin/env bash
# Queue line for @/issue/f768c925: builds the complete-call comparison of
# fixed waves and immediate refill, then runs or resumes it inside a
# benchmark window on one core of the wrapper's pinned set.
# GF2_LDPC_BUNDLES names the directory of the recorded bundle directories;
# the argument names the output directory, outside the tracked tree.
set -euo pipefail
out=${1:?usage: refill-cost.sh OUT_DIR}
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"
: "${GF2_LDPC_BUNDLES:?names the directory of the recorded bundle directories}"
flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"
cargo build --locked --release -p aff3ct-ldpc-gaps --bin refill-cost
exe="${CARGO_TARGET_DIR:-target}/release/refill-cost"
sha256sum "$exe"
exec "$flock" "$exe" "$out"
