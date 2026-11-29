#!/usr/bin/env bash
# @/issue/252814d8. Compare the fused product, end-to-end solve (including
# PLE), and both triangular solves on matched precomputed factors. The
# compiler runs outside the host lock.
set -euo pipefail
if [[ ${GF2_BENCH_WINDOW:-} != 1 ]]; then
    echo 'classical-probe: the window runner supplies GF2_BENCH_WINDOW=1' >&2
    exit 3
fi

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
cd "$root"
flock=$(python3 "$(git ls-files -- ':(glob)**/repository_files.py')" file ccx1-bench-flock.sh)
suite=gf256_gemm_conformance
test_name=both_classical_probe_settings_match_the_schoolbook_product_and_known_solution
exe=$(cargo test --locked --release -p gf2-core --features test-support --test "$suite" \
    --no-run --message-format=json | python3 -c '
import json, sys
(exe,) = (r["executable"] for line in sys.stdin if (r := json.loads(line)).get("executable")
          and r["target"]["name"] == sys.argv[1])
print(exe)' "$suite")
"$exe" --list --exact "$test_name" | grep -Fx "$test_name: test" > /dev/null
sha256sum "$exe"
export GF2_CCX1_CPUS=${GF2_CCX1_CPUS:-8}
export GF2_CLASSICAL_PROBE_HOST
GF2_CLASSICAL_PROBE_HOST=$(hostname)
echo "cpus=$GF2_CCX1_CPUS profile=release panel_threshold=structural samples=7 calls_per_sample=3"
exec "./$flock" "$exe" --exact "$test_name" --nocapture
