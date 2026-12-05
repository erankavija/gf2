#!/usr/bin/env bash
set -uo pipefail

repo_root=$(git rev-parse --show-toplevel) || {
  echo "error: not inside a git repository" >&2
  exit 2
}
cd "$repo_root" || exit 2

mapfile -d '' -t lock_files < <(git ls-files -z -- '*/Cargo.lock')
failures=0
diagnostics=$(mktemp)
trap 'rm -f "$diagnostics"' EXIT

for lock_file in "${lock_files[@]}"; do
  manifest="${lock_file%/Cargo.lock}/Cargo.toml"
  if cargo metadata --locked --format-version 1 --manifest-path "$manifest" \
      >/dev/null 2>"$diagnostics"; then
    printf 'ok lock file: %s\n' "$lock_file"
  else
    printf 'stale lock file: %s\n' "$lock_file" >&2
    cat "$diagnostics" >&2
    failures=1
  fi
done

exit "$failures"
