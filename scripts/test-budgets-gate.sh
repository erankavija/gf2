#!/usr/bin/env bash
# The `test-budgets` epic gate: the fast tier's nextest steps under the
# `budget` profile (15 s per-test kill, 60 s suite budget per run) on a quiet
# host.
#
#   scripts/test-budgets-gate.sh
#
# Quiet means at most GF2_QUIET_LOAD_PER_CORE (default 0.25) times the online
# core count of runnable or uninterruptible threads outside the gate's own run;
# GF2_QUIET_LOAD sets the bound directly. The gate exports a unique
# GF2_TEST_BUDGETS_RUN, and a thread whose process environment carries it is
# the gate's own, compiles a shared sccache server runs for the gate included.
# A busy host makes the gate wait, sampling every GF2_QUIET_POLL seconds
# (default 30). A run samples every GF2_QUIET_SAMPLE seconds (default 3, a
# fifth of the 15 s per-test budget) and repeats once the host is quiet if any
# sample was busy, so load never ends the gate.
#
# Exit 0 passes the gate and any other exit fails it: a budget failure on a
# quiet host exits 1, an unreadable process table 2, a signal 128 + its number
# after stopping the run. Only jit's runner timeout gives verdict error (jit
# exit 10), so a sustained busy host ends there. Cleanup sends TERM to marked
# descendants, then KILL after GF2_TEST_BUDGETS_GRACE seconds (default 5),
# including tests nextest starts in separate process groups.
#
# GF2_PROC (default /proc), GF2_TEST_BUDGETS_CMD (default the budget run below)
# and GF2_TEST_BUDGETS_SAMPLES (default unset: a file the sampler appends each
# sample's count to), plus GF2_TEST_BUDGETS_SAMPLER_HOOK (default unset: a
# command receiving the sampler PID before the budget starts) and
# GF2_TEST_BUDGETS_CLEANUP_HOOK (default unset: a command receiving the budget
# PID after cleanup sends TERM, before waiting), exist for the script's own test.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
PROC=${GF2_PROC:-/proc}
POLL=${GF2_QUIET_POLL:-30}
SAMPLE=${GF2_QUIET_SAMPLE:-$(awk 'BEGIN { print 15 / 5 }')}
CORES=$(getconf _NPROCESSORS_ONLN)
BOUND=${GF2_QUIET_LOAD:-$(awk -v c="$CORES" -v f="${GF2_QUIET_LOAD_PER_CORE:-0.25}" 'BEGIN { print c * f }')}
GF2_TEST_BUDGETS_RUN="$$-$(date +%s%N)"
export GF2_TEST_BUDGETS_RUN

# `scan threads ROOT` counts foreign runnable or uninterruptible threads;
# `scan stop ROOT` stops marked descendants even across process groups.
scan() {
  python3 - "$@" <<'PY'
import os, signal, sys, time
mode, proc = sys.argv[1:3]
mark = ("GF2_TEST_BUDGETS_RUN=" + os.environ["GF2_TEST_BUDGETS_RUN"]).encode()
def own(pid):
    try:
        with open(f"{proc}/{pid}/environ", "rb") as f:
            return mark in f.read().split(b"\0")
    except OSError:
        return False
pids = [p for p in os.listdir(proc) if p.isdigit()]
if mode == "stop":
    spare = {os.getpid(), int(os.environ["GF2_TEST_BUDGETS_RUN"].split("-", 1)[0])}
    watched = {}
    def live(pid):
        try:
            fields = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
            return None if fields[0] == "Z" else fields[19]
        except (FileNotFoundError, ProcessLookupError):
            return None
    deadline = time.monotonic() + float(os.environ.get("GF2_TEST_BUDGETS_GRACE", "5"))
    killed = False
    while True:
        for pid in filter(str.isdigit, os.listdir(proc)):
            if int(pid) not in spare and pid not in watched and own(pid):
                stamp = live(pid)
                if stamp is not None:
                    watched[pid] = stamp
                    try:
                        os.kill(int(pid), signal.SIGKILL if killed else signal.SIGTERM)
                    except ProcessLookupError:
                        pass
        remaining = [pid for pid, stamp in watched.items() if live(pid) == stamp]
        if not remaining:
            break
        if time.monotonic() >= deadline:
            if killed:
                sys.exit("test-budgets: descendants survived KILL: " + ", ".join(remaining))
            for pid in remaining:
                try:
                    os.kill(int(pid), signal.SIGKILL)
                except ProcessLookupError:
                    pass
            killed = True
            deadline = time.monotonic() + 2
        time.sleep(0.02)
    sys.exit()
count = 0
for pid in pids:
    try:
        tids = os.listdir(f"{proc}/{pid}/task")
    except OSError:
        continue
    active = 0
    for tid in tids:
        try:
            with open(f"{proc}/{pid}/task/{tid}/stat", "rb") as f:
                active += f.read().rsplit(b")", 1)[1].split()[0] in (b"R", b"D")
        except (OSError, IndexError):
            pass
    if active and not own(pid):
        count += active
print(count)
PY
}
below() { awk -v n="$1" -v b="$BOUND" 'BEGIN { exit !(n <= b) }'; }
unreadable() {
  echo "test-budgets: cannot read the process table under $PROC" >&2
  exit 2
}

sampler='' budget='' pause=''
# Stops the sampler and returns its verdict: 0 quiet, 1 busy, 2 unreadable.
stop_sampler() {
  local status=0
  if [[ -n "$sampler" ]]; then
    kill "$sampler" 2>/dev/null || true
    wait "$sampler" || status=$?
    # A sampler stopped before its trap is installed has taken no sample.
    ((status != 128 + 15)) || status=0
    sampler=
  fi
  return "$status"
}
cleanup() {
  stop_sampler || true
  if [[ -n "$budget" ]]; then
    local stopped=0
    scan stop "$PROC" || stopped=$?
    [[ -z "${GF2_TEST_BUDGETS_CLEANUP_HOOK:-}" ]] || "$GF2_TEST_BUDGETS_CLEANUP_HOOK" "$budget"
    # Do not block forever on a process stuck in uninterruptible sleep.
    if ((stopped == 0)); then wait "$budget" 2>/dev/null || true; fi
  fi
  if [[ -n "$pause" ]]; then
    kill "$pause" 2>/dev/null || true
    wait "$pause" 2>/dev/null || true
  fi
  return 0
}
trap cleanup EXIT
for signal in HUP INT TERM; do
  # shellcheck disable=SC2064 # the exit status is fixed per signal here
  trap "exit $((128 + $(kill -l "$signal")))" "$signal"
done

wait_quiet() {
  local announced='' n
  while :; do
    n=$(scan threads "$PROC") || unreadable
    below "$n" && return 0
    if [[ -z "$announced" ]]; then
      echo "test-budgets: waiting for a quiet host: $n runnable threads outside the gate above $BOUND ($CORES cores)" >&2
      announced=1
    fi
    sleep "$POLL" &
    pause=$!
    wait "$pause"
    pause=
  done
}

run_budget() {
  if [[ -n "${GF2_TEST_BUDGETS_CMD:-}" ]]; then
    bash -c "$GF2_TEST_BUDGETS_CMD" &
  else
    CARGO_CI_BUDGET=1 CARGO_CI_STEPS='^(test|test-build)$|-(build|nextest)$' "$ROOT/scripts/cargo-ci.sh" --all &
  fi
  budget=$!
  local result=0
  wait "$budget" || result=$?
  budget=
  return "$result"
}

while :; do
  wait_quiet
  (
    seen=0 sleeper=
    trap '[[ -z "$sleeper" ]] || { kill "$sleeper" 2>/dev/null || true; wait "$sleeper" 2>/dev/null || true; }; exit "$seen"' HUP INT TERM
    while :; do
      n=$(scan threads "$PROC") || exit 2
      below "$n" || seen=1
      [[ -z "${GF2_TEST_BUDGETS_SAMPLES:-}" ]] || echo "$n" >>"$GF2_TEST_BUDGETS_SAMPLES"
      sleep "$SAMPLE" &
      sleeper=$!
      wait "$sleeper"
      sleeper=
    done
  ) &
  sampler=$!
  [[ -z "${GF2_TEST_BUDGETS_SAMPLER_HOOK:-}" ]] || "$GF2_TEST_BUDGETS_SAMPLER_HOOK" "$sampler"
  rc=0
  run_budget || rc=$?
  busy=0
  stop_sampler || busy=$?
  ((busy != 2)) || unreadable
  n=$(scan threads "$PROC") || unreadable
  below "$n" || busy=1
  if ((busy)); then
    echo "test-budgets: the host became busy during the run (above $BOUND runnable threads outside the gate); repeating once it is quiet" >&2
    continue
  fi
  if ((rc == 0)); then
    echo "test-budgets: the budget profile passed on a quiet host (bound $BOUND, $CORES cores)"
    exit 0
  fi
  echo "test-budgets: the budget profile failed on a quiet host (bound $BOUND, $CORES cores)" >&2
  exit 1
done
