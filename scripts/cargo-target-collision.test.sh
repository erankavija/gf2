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
b="$a/linked worktree b"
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
  printf 'pub fn marker() -> u32 { include!("marker value.rs") }\n' >"$tree/src/lib.rs"
  printf '%s\n' "$marker" >"$tree/src/marker value.rs"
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
  python3 "$script_dir/cargo-target-provenance.py"
)

guarded_marker_test() {
  preflight "$1" && run_marker_test "$1"
}

expect_collision() {
  local storage="$1" origin="${2:-$b (registered worktree)}" library status=0
  library=$(find "$storage" -type f -name 'libcollision_fixture-*.rlib' -print -quit)
  if [[ -z "$library" || ! "$a/src/lib.rs" -ot "$library" ||
        ! "$a/src/marker value.rs" -ot "$library" ]]; then
    echo "FAIL: A's library source must predate B's artifact in $storage" >&2
    exit 1
  fi
  touch "$a/tests/own_marker.rs"
  guarded_marker_test "$a" >"$log" 2>&1 || status=$?
  if [[ $status != 1 ]] || ! grep -Fq "Cargo artifact collision for $a" "$log" ||
     ! grep -Fxq -e "  $library from $origin" -e "  ${library%.rlib}.rmeta from $origin" "$log" ||
     grep -q 'test result:' "$log"; then
    echo "FAIL: expected a preflight refusal before the marker test" >&2
    cat "$log" >&2
    exit 1
  fi

  if run_marker_test "$a" >"$log" 2>&1 ||
     ! grep -qF 'test result: FAILED' "$log" ||
     ! grep -qF 'left: 222' "$log" || ! grep -qF 'right: 111' "$log"; then
    echo "FAIL: plain Cargo did not link A's test to B's library" >&2
    cat "$log" >&2
    exit 1
  fi
}

touch -t 200001010000 "$a/src/lib.rs" "$a/src/marker value.rs" "$a/tests/own_marker.rs"
CARGO_TARGET_DIR="$fixture/private a" guarded_marker_test "$a"
guarded_marker_test "$b"
guarded_marker_test "$b"

CARGO_TARGET_DIR="$shared" run_marker_test "$b"
CARGO_TARGET_DIR="$shared" expect_collision "$shared"

mkdir "$a/.cargo"
printf '[build]\ntarget-dir = "../shared target"\n' >"$a/.cargo/config.toml"
expect_collision "$shared"
rm "$a/.cargo/config.toml"

CARGO_TARGET_DIR="$a/target" run_marker_test "$b"
expect_collision "$a/target"
mv "$a/target" "$fixture/foreign default target"

shared="$fixture/initially built by a"
CARGO_TARGET_DIR="$shared" guarded_marker_test "$a"
touch "$b/src/lib.rs" "$b/tests/own_marker.rs"
CARGO_TARGET_DIR="$shared" run_marker_test "$b"
CARGO_TARGET_DIR="$shared" expect_collision "$shared"

shared="$fixture/shared intermediates"
CARGO_BUILD_BUILD_DIR="$shared" run_marker_test "$b"
CARGO_BUILD_BUILD_DIR="$shared" expect_collision "$shared"

# Advancing even one library input makes Cargo rebuild the seeded artifact.
cp -a "$b/target/." "$a/target"
expect_collision "$a/target"
touch "$a/src/marker value.rs" "$a/tests/own_marker.rs"
guarded_marker_test "$a"
guarded_marker_test "$a"

shared="$fixture/shared explicit target"
host=$(rustc -vV | sed -n 's/^host: //p')
CARGO_BUILD_TARGET="$host" CARGO_TARGET_DIR="$shared" run_marker_test "$b"
CARGO_BUILD_TARGET="$host" CARGO_TARGET_DIR="$shared" expect_collision "$shared/$host"

# Artifacts name their producer after Git forgets the worktree.
shared="$fixture/removed producer"
CARGO_TARGET_DIR="$shared" run_marker_test "$b"
git -C "$a" worktree remove --force "$b"
CARGO_TARGET_DIR="$shared" expect_collision "$shared" "$b (unregistered root)"

# Exercise the LEB128 width boundary and a length byte equal to 0xC1
# in both the absolute crate-root string and the working directory.
(
  export LC_ALL=C
  crate_root=/src/lib.rs
  for length in 127 128 193; do
    for suffix in "$crate_root" ''; do
      printf -v padding '%*s' "$((length - ${#a} - 1 - ${#suffix}))" ''
      b="$a/${padding// /b}"
      measured="$b$suffix"
      [[ ${#measured} -eq $length ]]
      git -C "$a" worktree add -q --detach "$b" HEAD
      write_marker "$b" 222
      shared="$fixture/length $length suffix ${#suffix}"
      CARGO_TARGET_DIR="$shared" run_marker_test "$b"
      printf 'Checking collision with working directory %s bytes and crate root %s bytes\n' \
        "${#b}" "$((${#b} + ${#crate_root}))"
      CARGO_TARGET_DIR="$shared" expect_collision "$shared"
      git -C "$a" worktree remove --force "$b"
    done
  done
)

# A moved checkout's own earlier artifacts name its former root.
moved="$fixture/moved a"
mv "$a" "$moved"
touch "$moved/tests/own_marker.rs"
if preflight "$moved" >"$log" 2>&1 ||
   ! grep -q "^  $moved/target/.*/libcollision_fixture-[0-9a-f]*\.r" "$log" ||
   ! grep -Fq " from $a (unregistered root)" "$log" ||
   ! grep -Fq 'names a former location of this checkout' "$log"; then
  echo "FAIL: expected a refusal of the moved checkout's earlier artifacts" >&2
  cat "$log" >&2
  exit 1
fi
