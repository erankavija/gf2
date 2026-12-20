#!/usr/bin/env bash
# Queue line for @/issue/f768c925: builds the fixed-wave cost measurement,
# then runs or resumes it inside a benchmark window on one core of the
# wrapper's pinned set. GF2_LDPC_INPUT_ROOT names the recorded input root.
set -euo pipefail
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"
: "${GF2_LDPC_INPUT_ROOT:?names the directory holding bundles/}"
flock="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)"
output=target/aff3ct-ldpc-gaps/fixed-wave-cost
cargo build --release -p aff3ct-ldpc-gaps --bin fixed-wave-cost
exec "$flock" "${CARGO_TARGET_DIR:-target}/release/fixed-wave-cost" "$output"
