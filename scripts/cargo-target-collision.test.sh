#!/usr/bin/env bash
# Run with bash scripts/cargo-target-collision.test.sh.
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd -P)
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
cp "$script_dir/../rust-toolchain.toml" "$fixture/"

unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR RUSTC_WORKSPACE_WRAPPER
export CARGO_HOME="$fixture/cargo-home" CARGO_NET_OFFLINE=true RUSTC_WRAPPER=

a="$fixture/worktree a"
b="$fixture/worktree b"
shared="$fixture/shared target"
log="$fixture/test.log"

git init -q "$a"
mkdir -p "$a/src" "$a/tests"
cat >"$a/Cargo.toml" <<'EOF'
[package]
name = "collision_fixture"
version = "0.1.0"
edition = "2021"
EOF

write_marker() {
  local tree="$1" marker="$2"
  printf 'pub fn marker() -> u32 { %s }\n' "$marker" >"$tree/src/lib.rs"
  printf '#[test]\nfn own_marker() { assert_eq!(collision_fixture::marker(), %s); }\n' \
    "$marker" >"$tree/tests/own_marker.rs"
}

write_marker "$a" 111
git -C "$a" add Cargo.toml src tests
git -C "$a" -c user.name=Fixture -c user.email=fixture@example.invalid \
  -c core.hooksPath=/dev/null commit -qm fixture --no-gpg-sign
git -C "$a" worktree add -q --detach "$b" HEAD
write_marker "$b" 222

run_marker_test() (
  cd "$1"
  cargo test --test own_marker
)

preflight() (
  cd "$1"
  python3 "$script_dir/cargo-target-owner.py"
)

expect_refusal() {
  local tree="$1" reason="$2"
  if preflight "$tree" >"$log" 2>&1 ||
     ! grep -qF "$reason" "$log" || ! grep -qF "$tree" "$log" ||
     ! grep -qF "$shared" "$log"; then
    echo "FAIL: expected $reason for $tree" >&2
    cat "$log" >&2
    exit 1
  fi
}

touch -t 200001010000 "$a/src/lib.rs" "$a/tests/own_marker.rs"
CARGO_TARGET_DIR="$shared" preflight "$b"
CARGO_TARGET_DIR="$shared" run_marker_test "$b"
CARGO_TARGET_DIR="$shared" preflight "$b"
library=$(find "$shared" -type f -name 'libcollision_fixture-*.rlib' -print -quit)
if [[ -z "$library" || ! "$a/src/lib.rs" -ot "$library" ]]; then
  echo "FAIL: A's library source must predate B's artifact" >&2
  exit 1
fi

# Only A's test becomes newer than B's compiled library.
touch "$a/tests/own_marker.rs"
CARGO_TARGET_DIR="$shared" expect_refusal "$a" 'Cargo target collision'
grep -qF "$b" "$log"
mkdir "$a/.cargo"
printf '[build]\ntarget-dir = "../shared target"\n' >"$a/.cargo/config.toml"
expect_refusal "$a" 'Cargo target collision'
grep -qF "$b" "$log"
if run_marker_test "$a" >"$log" 2>&1; then
  echo "FAIL: plain Cargo did not reproduce cross-worktree reuse" >&2
  cat "$log" >&2
  exit 1
fi
if ! grep -qF 'test result: FAILED' "$log" ||
   ! grep -qF 'left: 222' "$log" || ! grep -qF 'right: 111' "$log"; then
  cat "$log" >&2
  exit 1
fi

rm "$a/.cargo/config.toml"

# A cache seed can bring another checkout's record into the default target.
cp -R "$shared" "$a/target"
preflight "$a"
if [[ $(cat "$a/target/.cargo-ci-workspace") != "$a" ]]; then
  echo "FAIL: the default target's owner record must name $a" >&2
  exit 1
fi
mv "$a/target" "$fixture/seeded target"

preflight "$a"
run_marker_test "$a"
run_marker_test "$b"
preflight "$b"

# An external target built by plain Cargo has no ownership record.
shared="$fixture/legacy target"
CARGO_TARGET_DIR="$shared" run_marker_test "$b"
CARGO_TARGET_DIR="$shared" expect_refusal "$a" 'unknown owner'
