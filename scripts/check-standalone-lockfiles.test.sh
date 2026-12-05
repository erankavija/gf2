#!/bin/sh
set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
checker="$script_dir/check-standalone-lockfiles.sh"
scratch=$(mktemp -d "${TMPDIR:-/tmp}/standalone-lockfiles-test.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
repo="$scratch/repo"
mkdir -p "$repo/standalone/src" "$repo/middle/src" "$repo/leaf/src"

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_CEILING_DIRECTORIES
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null CARGO_NET_OFFLINE=true

cat >"$repo/standalone/Cargo.toml" <<'EOF'
[package]
name = "standalone"
version = "0.1.0"
edition = "2021"

[dependencies]
middle = { path = "../middle" }
EOF
cat >"$repo/middle/Cargo.toml" <<'EOF'
[package]
name = "middle"
version = "0.1.0"
edition = "2021"

[dependencies]
leaf = { path = "../leaf" }
EOF
cat >"$repo/leaf/Cargo.toml" <<'EOF'
[package]
name = "leaf"
version = "0.1.0"
edition = "2021"
EOF
: >"$repo/standalone/src/lib.rs"
: >"$repo/middle/src/lib.rs"
: >"$repo/leaf/src/lib.rs"
cat >"$repo/standalone/Cargo.lock" <<'EOF'
version = 4

[[package]]
name = "standalone"
version = "0.1.0"
dependencies = [
 "middle",
]

[[package]]
name = "middle"
version = "0.1.0"
dependencies = [
 "leaf",
]
EOF

git -C "$repo" init -q
git -C "$repo" -c user.name=test -c user.email=test@example.invalid add .
git -C "$repo" -c user.name=test -c user.email=test@example.invalid \
  -c commit.gpgsign=false commit -q -m 'fixture with stale lock file'

if (cd "$repo" && "$checker") >"$scratch/stale.out" 2>&1; then
  fail 'checker accepted a lock file missing the leaf package'
fi
if ! grep -Fx 'stale lock file: standalone/Cargo.lock' "$scratch/stale.out" >/dev/null; then
  cat "$scratch/stale.out" >&2
  fail 'checker failure did not name standalone/Cargo.lock'
fi

cargo generate-lockfile --offline --manifest-path "$repo/standalone/Cargo.toml"
if ! (cd "$repo" && "$checker") >"$scratch/fresh.out" 2>&1; then
  cat "$scratch/fresh.out" >&2
  fail 'checker rejected the fresh lock file'
fi
if ! grep -Fx 'ok lock file: standalone/Cargo.lock' "$scratch/fresh.out" >/dev/null; then
  cat "$scratch/fresh.out" >&2
  fail 'checker did not report the fresh lock file'
fi
