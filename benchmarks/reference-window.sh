#!/usr/bin/env bash
# Run prebuilt reference drivers in the pinned image under the benchmark-window lock.
set -euo pipefail

repo="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
case "${1:-}" in
    --prime-eligibility|--list|--dense-list|--check|--check-fixtures)
        exec python3 "$repo/benchmarks/reference-window.py" "$@"
        ;;
esac
lookup="$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')"
lock="$(cd "$repo" && python3 "$lookup" file ccx1-bench-flock.sh)"
exec "$repo/$lock" python3 "$repo/benchmarks/reference-window.py" "$@"
