#!/usr/bin/env bash
# Run prebuilt benchmark executables under the canonical benchmark-window lock.
set -euo pipefail

repo="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
lookup="$(git -C "$repo" ls-files -- ':(glob)**/repository_files.py')"
lock="$(cd "$repo" && python3 "$lookup" file ccx1-bench-flock.sh)"
mode=--window
case "${1:-}" in
    --dense) mode=--dense-window; shift ;;
    --all) mode=--all-window; shift ;;
esac
exec "$repo/$lock" python3 "$repo/benchmarks/reference-window.py" "$mode" "$@"
