#!/usr/bin/env bash
# CCX1 flock-guarded benchmark wrapper.
#
# Usage:
#   ./dev/scripts/ccx1-bench-flock.sh <args>
#   ./dev/scripts/ccx1-bench-flock.sh --full-host <args>
#
# Takes the /tmp/gf2-ccx1.lock mutex, holds the performance policy, and
# reports it before running the command pinned to GF2_CCX1_CPUS. It
# releases the policy before unlocking.
#
# GF2_CCX1_CPUS is a `taskset -c` CPU list and the only pinning configuration
# point. The default takes one thread per core in one shared L3 group
# within the inherited affinity.
#
# --full-host holds the same canonical mutex but deliberately omits taskset.
# Use it for a benchmark whose named configuration requires the full processor;
# it does not create a second lock domain or weaken serialization.
#
# ## Lock lifetime
#
# The lock is released when the command exits, even if it left a daemon
# running.
#
# The command inherits the mutex descriptor, and so does every process it
# starts: the benchmark runner and the calibration harness refuse to measure
# without an inherited descriptor for the held lock (`host::inherited_lock` in
# dev/tools/tuning-campaign-support, `observed_lock_file` in
# experiments/tuning-calibration/benches/core.rs). A flock lock is released by
# an unlock or once every copy of its descriptor is closed, so an inherited
# copy in a daemon the command leaves running — a compiler-cache server is the
# case that arises in practice — would hold the mutex for as long as that
# daemon lived, and every acquirer on the host would wait for it. The wrapper
# closes that path by unlocking the mutex once the command exits, which
# releases it whatever copies remain.
#
# HUP, INT and TERM are forwarded to the command. The wrapper waits
# for the command before restoring the policy and unlocking. SIGKILL cannot
# be caught: if the wrapper is killed with it,
# the unlock cannot run and the mutex stays held until the command and every
# process holding a copy of its descriptor, a daemon included, have exited.
set -euo pipefail

# Invoker policy (2026-09-13): the host is never locked during a working
# session; every stated result runs in the benchmark window, which
# exports GF2_BENCH_WINDOW=1. Outside it this wrapper refuses to run.
if [[ -z "${GF2_BENCH_WINDOW:-}" ]]; then
  echo "ccx1-bench-flock: refusing to take the host mutex outside a benchmark window (GF2_BENCH_WINDOW is unset); queue the run in dev/scripts/bench-window/queue.tsv" >&2
  exit 3
fi

LOCK_FILE="${GF2_CCX1_LOCK:-/tmp/gf2-ccx1.lock}"
test -f "$LOCK_FILE" || touch "$LOCK_FILE"

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if [[ "${1:-}" == "--full-host" ]]; then
  shift
  test "$#" -gt 0 || {
    echo "usage: $0 [--full-host] <command> [args...]" >&2
    exit 2
  }
  PIN=()
  cpus=''
else
  cpus=${GF2_CCX1_CPUS:-}
  if [[ -z $cpus ]]; then
    root=$(git -C "$here" rev-parse --show-toplevel)
    cpus=$(python3 "$root/experiments/common/bench_topology.py" group)
  fi
  export GF2_CCX1_CPUS="$cpus"
  PIN=(taskset -c "$cpus")
fi

# shellcheck source=dev/scripts/with-held-clock.sh
source "$here/with-held-clock.sh"

exec {LOCK_FD}<"$LOCK_FILE"
flock -x "$LOCK_FD"

trap 'clock_exit "$?" flock -u "$LOCK_FD"' EXIT
clock_hold "$cpus" || exit $?
clock_run "${PIN[@]}" "$@"
