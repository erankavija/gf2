#!/usr/bin/env bash
set -euo pipefail

# Runs the dispatch modules' unit tests and the matching integration targets
# in one build of the lane packages with their default features minus `simd`.
#
# Usage:
#   scripts/scalar-lane-tests.sh [nextest args...]
#   scripts/scalar-lane-tests.sh --list-selection
#
# Before the run it prints, one `scalar lane:` line per workspace package of
# the build, the feature list Cargo resolves with dev-dependencies included,
# and exits 1 when a list names `simd`: a dev-dependency that enables the
# feature would otherwise turn the run into a second SIMD-lane run unnoticed.

cd "$(dirname "$0")/.."

packages=(gf2-core gf2-algebra gf2-coding)

metadata=$(cargo metadata --no-deps --format-version 1)
features=$(python3 -B -c '
import json, sys

print(",".join(
    package["name"] + "/" + feature
    for package in json.load(sys.stdin)["packages"]
    if package["name"] in sys.argv[1:]
    for feature in package["features"]["default"]
    if feature != "simd"
))' "${packages[@]}" <<<"$metadata")

selection=("${packages[@]/#/--package=}" --no-default-features --features "$features")

# A workspace package prints with its path in parentheses; a registry package
# does not, so the pattern keeps the former.
resolved=$(cargo tree "${selection[@]}" -e normal,dev --prefix none -f '{p} [{f}]' |
  sed -nE 's|^([^ ]+ v[^ ]+) \(/[^)]*\) (\[[^]]*\]).*|scalar lane: \1 \2|p' | sort -u)
echo "$resolved"

if grep -qE '[[,]simd[],]' <<<"$resolved"; then
  echo "ERROR: the scalar-lane build resolves the simd feature" >&2
  exit 1
fi

args=$(python3 -B "$(dirname "$0")/scalar-lane-selection.py" "$resolved" "${packages[@]}" <<<"$metadata")
if [[ ${1:-} == --list-selection ]]; then
  echo "$args"
  exit 0
fi
mapfile -t targets <<<"$args"
exec cargo nextest run "${selection[@]}" "${targets[@]}" "$@"
