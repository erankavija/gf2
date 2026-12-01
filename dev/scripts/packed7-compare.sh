#!/usr/bin/env bash
# Run in the benchmark window, or pass --check for untimed qualification.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
target=(-p gf2-kernels-simd --example compare_packed7 --features test-support --release --locked)
printf 'host=%s\n' "$(hostname)"
if [[ $# == 1 && $1 == --check ]]; then
    exec cargo run "${target[@]}" -- --check
elif (( $# != 0 )); then
    echo "usage: $0 [--check]" >&2
    exit 2
fi
executable=$(cargo build "${target[@]}" --message-format=json-render-diagnostics | python3 -c '
import json, sys

(binary,) = (item["executable"] for item in map(json.loads, sys.stdin)
             if item.get("executable") and item["target"]["name"] == "compare_packed7")
print(binary)
')
wrapper=$(git ls-files -- ':(glob)**/ccx1-bench-flock.sh')
exec "$wrapper" "$executable" --measure
