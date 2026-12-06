#!/usr/bin/env bash
# Exercise fixture attribution through cargo-ci without building anything.
set -euo pipefail

cd "$(dirname "$0")/.."
test_root=$(mktemp -d)
outside_pid=
cleanup() {
  if [ -n "$outside_pid" ]; then
    kill "$outside_pid" 2>/dev/null || true
    wait "$outside_pid" 2>/dev/null || true
  fi
  rm -rf "$test_root"
}
trap cleanup EXIT
fail() { printf 'FAIL: %s\n%s\n' "$1" "$out" >&2; exit 1; }

shared="$test_root/shared"
mkdir -p "$shared" "$test_root/bin"
mkfifo "$test_root/ready" "$test_root/created"
cat >"$test_root/bin/cargo" <<'SH'
#!/bin/sh
set -eu
case "$1" in
  --version) echo 'cargo 1.95.0 (fake self-test)' ;;
  metadata)
    python3 -c 'import json, os; print(json.dumps(dict(workspace_root=os.getcwd(),
      target_directory=os.environ["TMPDIR"], build_directory=os.environ["TMPDIR"],
      workspace_members=[], packages=[])))'
    ;;
  nextest)
    case "$FIXTURE_CASE" in
      outside)
        echo ready >"$FIXTURE_TEST_ROOT/ready"
        read -r created <"$FIXTURE_TEST_ROOT/created"
        [ "$created" = created ]
        ;;
      inside) mkdir -p "$TMPDIR/tuning-campaign-support-inside" "$TMPDIR/.gf2-scratch-$(id -u)/run-test/nested-fixture" ;;
    esac
    ;;
  *) exit 99 ;;
esac
SH
chmod +x "$test_root/bin/cargo"

run_ci() {
  PATH="$test_root/bin:$PATH" TMPDIR="$shared" CARGO_CI_NO_SCCACHE=1 \
    CARGO_CI_STEPS='^test$' CARGO_CI_STEP_LOG_DIR='' \
    FIXTURE_TEST_ROOT="$test_root" FIXTURE_CASE="$1" ./scripts/cargo-ci.sh
}

# The sibling process creates its fixture after the selected step starts,
# and signals the step only after the directory exists.
(
  read -r ready <"$test_root/ready"
  [ "$ready" = ready ]
  if mkdir "$shared/tuning-campaign-support-outside"; then
    echo created
  else
    echo failed
  fi >"$test_root/created"
) &
outside_pid=$!
out=$(run_ci outside 2>&1) || fail 'outside fixture failed cargo-ci'
[ -d "$shared/tuning-campaign-support-outside" ] || fail 'outside fixture is missing'
wait "$outside_pid"
outside_pid=
grep -Fq '✓ fixture-leak: none' <<<"$out" || fail 'missing clean fixture verdict'

rc=0
out=$(run_ci inside 2>&1) || rc=$?
[ "$rc" = 1 ] || fail "inside fixture should fail cargo-ci with exit 1, got $rc"
grep -Fq '✗ fixture-leak: FAILED' <<<"$out" || fail 'missing failed fixture verdict'
grep -Eq '/tuning-campaign-support-inside$' <<<"$out" || fail 'inside fixture was not named'
grep -Fq '/.gf2-scratch-'"$(id -u)"'/run-test/nested-fixture' <<<"$out" || fail 'nested fixture was not named'
! grep -Fq 'tuning-campaign-support-outside' <<<"$out" || fail 'outside fixture was named'

echo 'cargo-ci-fixture-leak: ok'
