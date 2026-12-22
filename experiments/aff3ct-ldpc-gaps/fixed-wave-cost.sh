#!/usr/bin/env bash
# Fixed-wave cost measurement of @/issue/f768c925: builds it, then runs or
# resumes its stated configuration pinned through bench-pin.sh. A stated result
# needs a quiet host, which the caller arranges. GF2_LDPC_INPUT_ROOT names the
# recorded input root.
set -euo pipefail
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"
: "${GF2_LDPC_INPUT_ROOT:?names the directory holding bundles/}"
pin="$repo/$(python3 "$repo/$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)"
output=target/aff3ct-ldpc-gaps/fixed-wave-cost
cargo build --release -p aff3ct-ldpc-gaps --bin fixed-wave-cost
exec "$pin" "${CARGO_TARGET_DIR:-target}/release/fixed-wave-cost" --window "$output"
