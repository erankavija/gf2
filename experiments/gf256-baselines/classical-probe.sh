#!/usr/bin/env bash
# @/issue/252814d8. Without an argument it times the window result on
# GF2_CCX1_CPUS (default 8), which needs a quiet host the caller arranges.
# --check qualifies the same operands, selectors and route witnesses without
# taking any timings.
set -euo pipefail
case "${1:-}" in
    --check | '') ;;
    *) echo 'usage: classical-probe.sh [--check]' >&2; exit 2 ;;
esac
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
cd "$root"
exe=$(cargo build --locked --release -p gf256-baselines --features classical-probe \
    --example classical_probe --message-format=json | python3 -c '
import json, sys
(exe,) = (r["executable"] for line in sys.stdin if (r := json.loads(line)).get("executable")
          and r["target"]["name"] == "classical_probe")
print(exe)')
sha256sum "$exe"
if [[ ${1:-} == --check ]]; then
    exec "$exe" --check
fi
pin=$(python3 "$(git ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)
export GF2_CCX1_CPUS=${GF2_CCX1_CPUS:-8}
echo "cpus=$GF2_CCX1_CPUS profile=release seeds=0x9eed0011,0x9eed0012 panel_threshold=structural samples=7 calls_per_sample=3"
exec "./$pin" "$exe" --window "$(hostname)"
