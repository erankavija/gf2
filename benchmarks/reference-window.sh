#!/usr/bin/env bash
# Run prebuilt reference drivers in the pinned image, pinned to the benchmark CPU set.
set -euo pipefail

repo="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
case "${1:-}" in
    --prime-eligibility|--list|--dense-list|--check|--check-fixtures)
        exec python3 "$repo/benchmarks/reference-window.py" "$@"
        ;;
esac
lookup="$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')"
pin="$(cd "$repo" && python3 "$lookup" file bench-pin.sh)"
if [[ ${1:-} == --square-m4ri ]]; then
    shift
    export GF2_CCX1_CPUS=${GF2_CCX1_CPUS:-8}
    exec "$repo/$pin" python3 "$repo/benchmarks/square-m4ri.py" "$@"
fi
exec "$repo/$pin" python3 "$repo/benchmarks/reference-window.py" "$@"
