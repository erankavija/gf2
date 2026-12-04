#!/usr/bin/env bash
# Behavioral test for scripts/nextest-gpu-lock.sh. Every lock is a file under
# $TMP, so the host-wide GPU lock is never touched. A fixture holder keeps its
# lock until the test releases it or removes $TMP.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WRAP="$ROOT/scripts/nextest-gpu-lock.sh"
TMP=$(mktemp -d)
HOLDER=
cleanup() {
  [[ -n "$HOLDER" ]] && kill "$HOLDER" 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup EXIT

export GF2_GPU_LOCK="$TMP/gpu.lock"
fail() { echo "FAIL: $*" >&2; exit 1; }

# A probe that reports whether the lock is free to a process outside the
# wrapper's descriptor.
# shellcheck disable=SC2016 # expanded by the probing shell
probe='if flock -n "$GF2_GPU_LOCK" true; then echo free; else echo held; fi'

# --- 1. A test in a locked group holds the lock while it runs --------------
out=$("$WRAP" bash -c "$probe")
[[ "$out" == held ]] || fail "locked-group test ran without the lock: $out"
out=$(bash -c "$probe")
[[ "$out" == free ]] || fail "lock not released after the test exited: $out"

# --- 2. Exit status passes through ------------------------------------------
rc=0
"$WRAP" bash -c 'exit 7' || rc=$?
[[ "$rc" == 7 ]] || fail "exit status 7 became $rc"

# Every handover waits on an event; cargo-ci bounds the step.
await() { until eval "$1"; do sleep 0.02; done; }

# --- 3. A contended test waits, then runs once the holder releases ---------
# shellcheck disable=SC2016 # expanded by the holding shell
flock "$GF2_GPU_LOCK" bash -c 'touch "$1/held"; until [[ -e $1/release || ! -d $1 ]]; do sleep 0.02; done' _ "$TMP" &
HOLDER=$!
# shellcheck disable=SC2016 # await evaluates its condition
await '[[ -e $TMP/held ]]'
# shellcheck disable=SC2016 # expanded by the wrapped shell
"$WRAP" bash -c '[[ -e $1/release ]] && echo ran-after-release' _ "$TMP" >"$TMP/out4" 2>"$TMP/err4" &
contended=$!
# shellcheck disable=SC2016 # await evaluates its condition
await 'grep -qF "waiting for" "$TMP/err4" || ! kill -0 "$contended" 2>/dev/null'
grep -qF "waiting for the host-wide GPU lock $GF2_GPU_LOCK" "$TMP/err4" ||
  fail "contended test did not wait naming the lock: $(cat "$TMP/out4" "$TMP/err4")"
touch "$TMP/release"
wait "$HOLDER"
HOLDER=
rc=0
wait "$contended" || rc=$?
[[ "$rc" == 0 && "$(cat "$TMP/out4")" == ran-after-release ]] ||
  fail "contended test did not run once the holder released: rc=$rc $(cat "$TMP/out4" "$TMP/err4")"

# --- 4. A test terminated while waiting fails naming the lock --------------
# nextest ends a test that exceeds its budget with SIGTERM to its process group.
# shellcheck disable=SC2016 # expanded by the holding shell
flock "$GF2_GPU_LOCK" bash -c 'touch "$1/held5"; until [[ -e $1/release5 || ! -d $1 ]]; do sleep 0.02; done' _ "$TMP" &
HOLDER=$!
# shellcheck disable=SC2016 # await evaluates its condition
await '[[ -e $TMP/held5 ]]'
# shellcheck disable=SC2016 # expanded by the setsid shell
setsid bash -c 'echo $$ >"$1/pgid.tmp"; mv "$1/pgid.tmp" "$1/pgid"; exec "$2" bash -c "echo ran"' \
  _ "$TMP" "$WRAP" >"$TMP/out5" 2>"$TMP/err5" &
waiter=$!
# shellcheck disable=SC2016 # await evaluates its condition
await '[[ -e $TMP/pgid ]] || ! kill -0 "$waiter" 2>/dev/null'
# The wrapper starts its background flock after installing the TERM trap.
# shellcheck disable=SC2016 # await evaluates its condition
await 'pgrep -g "$(cat "$TMP/pgid")" -x flock >/dev/null || ! kill -0 "$waiter" 2>/dev/null'
kill -0 "$waiter" 2>/dev/null || fail "test ran or exited without waiting: $(cat "$TMP/out5" "$TMP/err5")"
kill -TERM -- "-$(cat "$TMP/pgid")"
rc=0
wait "$waiter" || rc=$?
[[ "$rc" != 0 ]] || fail "test terminated while waiting reported success"
[[ ! -s "$TMP/out5" ]] || fail "test ran without the lock: $(cat "$TMP/out5")"
grep -qF "timed out waiting for the host-wide GPU lock $GF2_GPU_LOCK" "$TMP/err5" ||
  fail "terminated waiter did not name the lock: $(cat "$TMP/err5")"
touch "$TMP/release5"
wait "$HOLDER"
HOLDER=

# --- 5. The filter check rejects a script filter that differs ---------------
CHECK="$ROOT/scripts/check-gpu-lock-filter.py"
python3 -B "$CHECK" >/dev/null || fail "filter check rejects the committed config"
cp "$ROOT/.config/nextest.toml" "$TMP/nextest.toml"
python3 - "$TMP/nextest.toml" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
i = s.index("[[profile.default.scripts]]")
s = s[:i] + s[i:].replace("binary(gpu_dispatcher)", "binary(gpu_dispatcher_typo)", 1)
open(p, "w").write(s)
PY
if python3 -B "$CHECK" "$TMP/nextest.toml" 2>"$TMP/err6"; then
  fail "filter check accepted a script filter that differs from the gpu-serial override"
fi
grep -qF "differs from the 'gpu-serial' override filter" "$TMP/err6" ||
  fail "filter check failed for another reason: $(cat "$TMP/err6")"

# --- 6. The standalone config reaches the shared wrapper and is checked -----
HIP_ROOT="$ROOT/crates/gf2-kernels-hip"
HIP_CONFIG="$HIP_ROOT/.config/nextest.toml"
HIP_WRAP=$(python3 -B - "$HIP_CONFIG" <<'PY'
import sys
import tomllib
with open(sys.argv[1], "rb") as f:
    command = tomllib.load(f)["scripts"]["wrapper"]["gpu-lock"]["command"]
assert command["relative-to"] == "workspace-root"
print(command["command-line"])
PY
)
out=$(cd "$HIP_ROOT" && GF2_GPU_LOCK="$TMP/hip-gpu.lock" "$HIP_WRAP" bash -c "$probe")
[[ "$out" == held ]] || fail "standalone HIP wrapper ran without the shared lock: $out"
python3 -B - "$HIP_CONFIG" "$TMP/hip-nextest.toml" <<'PY'
import sys
from pathlib import Path
s = Path(sys.argv[1]).read_text()
i = s.index("[[profile.default.scripts]]")
s = s[:i] + s[i:].replace("package(gf2-kernels-hip)", "package(typo)", 1)
Path(sys.argv[2]).write_text(s)
PY
if python3 -B "$CHECK" "$ROOT/.config/nextest.toml" "$TMP/hip-nextest.toml" 2>"$TMP/err7"; then
  fail "filter check accepted a differing standalone HIP script filter"
fi
grep -qF "hip-nextest.toml: the 'gpu-lock' script filter differs" "$TMP/err7" ||
  fail "standalone filter check failed for another reason: $(cat "$TMP/err7")"

echo "nextest-gpu-lock: all checks passed"
