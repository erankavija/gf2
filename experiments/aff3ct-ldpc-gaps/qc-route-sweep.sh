#!/usr/bin/env bash
# Route sweep of @/issue/c62356d2: builds the sweep, then runs or resumes it on
# the full host. A stated result needs a quiet host, which the caller arranges.
set -euo pipefail
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"
output=target/aff3ct-ldpc-gaps/qc-route-sweep
cargo build --release -p aff3ct-ldpc-gaps --bin qc-route-sweep
exec target/release/qc-route-sweep "$output"
