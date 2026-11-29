#!/usr/bin/env bash
# Benchmark-window entry point for @/issue/2c109c8d. Prints one CSV row per
# field, order, and route. Parallel rows use an explicit 1,024-subset chunk.
set -euo pipefail

if [[ "${GF2_BENCH_WINDOW:-}" != 1 ]]; then
    echo "parallel-permanent-window.sh requires the benchmark window" >&2
    exit 3
fi
if (( $(nproc) < 12 )); then
    echo "parallel-permanent-window.sh requires at least 12 available CPUs" >&2
    exit 2
fi

repo="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$repo"
lookup="$(git ls-files -- ':(glob)**/repository_files.py')"
lock="$(python3 "$lookup" file ccx1-bench-flock.sh)"
primary="$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$primary/target/2c109c8d-window}"
example=parallel_permanent_comparison
cargo build --locked --release -p permanent-benchmarks \
    --features 'parallel simd test-support f5 f7' --example "$example"
exec "$repo/$lock" --full-host "$CARGO_TARGET_DIR/release/examples/$example" "$(hostname)"
