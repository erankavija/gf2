#!/usr/bin/env bash
# Benchmark window.
#
# Invoker policy (2026-09-13): the host is never locked during a working
# session; every stated result runs in a benchmark window outside the session,
# and indications run without the host mutex at any time.
# This script is that window. It exports GF2_BENCH_WINDOW=1, which is what
# lets dev/scripts/ccx1-bench-flock.sh take the host mutex. Outside the window,
# ccx1-bench-flock.sh refuses execution (exit 3). It runs the
# jobs listed in queue.tsv beside it, one after another, each from its worker
# worktree root. It holds the performance policy for the window and logs the
# policy before the first job. The policy is restored when the window exits.
#
# queue.tsv: one job per line, tab-separated:
#   issue  worktree (repo-relative)  estimated minutes  command
# Lines starting with '#' and blank lines are ignored. The command runs under
# `bash -c` from the worktree root; it takes the CCX1 lock itself through the
# campaign launcher, so this script holds no lock.
#
# Runtime state lives in $GF2_WINDOW_STATE (default <repo>/.agents/bench-window):
# window.log (append-only orchestration log), <job-key>.out (job output) and
# <job-key>.done markers. Re-running the window skips completed jobs; an
# interrupted campaign resumes under its own identity without repeating cells.
# Each campaign's own execution log stays the authoritative record of its run.
#
# Host-local external inputs (comparator trees, install prefixes, recorded
# bundles) live under $GF2_EXT_ROOT (default <repo>/.agents/ext), which the
# window exports to every job; a queue command names an input as
# "$GF2_EXT_ROOT/<id>/...", independent of its worktree's depth.
#
# Before every job that will run, the window waits until the one-minute load
# average is below LOAD_MAX, polling every LOAD_POLL_S seconds for at most
# LOAD_WAIT_MAX_S seconds, so a job never starts in the previous job's load
# tail. When the bound passes with the host still loaded, it logs that and
# starts the job anyway, so a window is never lost to a busy host; the job's
# own start line records the load it ran under and, when the bound passed,
# carries load_bound_passed=1 before command=. GF2_WINDOW_LOAD_MAX,
# GF2_WINDOW_LOAD_WAIT_MAX_S, GF2_WINDOW_LOAD_POLL_S, GF2_WINDOW_LOADAVG (a
# file in /proc/loadavg format), GF2_WINDOW_CLOCK (the wait's clock) and
# GF2_WINDOW_QUEUE (the queue file) override these for testing.
#
# A window runs the jobs whose estimated minutes are at most MAX_EST_MIN and
# logs every longer job as deferred. The default, 5, is the longest pause a
# working session's builds take for a window; the night window sets
# GF2_WINDOW_MAX_EST_MIN=0, which lifts the cap.
#
# Any other argument list prints a usage line and exits 2 before the window
# opens. --print-root prints the resolved repository root and --print-ext-root the
# external-input root; each exits before the window opens. --load-wait-only runs the load wait into the window log and exits
# before the window opens, and --cap-check <minutes> exits 0 when a job of
# that estimate runs under the cap and 1 when it is deferred;
# run-window.test.sh drives both.
set -uo pipefail

LOAD_MAX="${GF2_WINDOW_LOAD_MAX:-4.0}"
LOAD_WAIT_MAX_S="${GF2_WINDOW_LOAD_WAIT_MAX_S:-1800}"
LOAD_POLL_S="${GF2_WINDOW_LOAD_POLL_S:-30}"
LOADAVG="${GF2_WINDOW_LOADAVG:-/proc/loadavg}"
MAX_EST_MIN="${GF2_WINDOW_MAX_EST_MIN:-5}"
bound_passed=0

under_cap() { ((MAX_EST_MIN == 0 || $1 <= MAX_EST_MIN)); }
case "$#:${1:-}" in
    0: | 1:--print-root | 1:--print-ext-root | 1:--load-wait-only | 2:--cap-check) ;;
    *)
        echo "usage: run-window.sh [--print-root | --print-ext-root | --load-wait-only | --cap-check <minutes>]" >&2
        exit 2
        ;;
esac
if [[ "${1:-}" == --cap-check ]]; then
    under_cap "$2"
    exit
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel) || exit 1
state="${GF2_WINDOW_STATE:-$repo/.agents/bench-window}"
export GF2_EXT_ROOT="${GF2_EXT_ROOT:-$repo/.agents/ext}"
if [[ "${1:-}" == --print-root ]]; then
    printf '%s\n' "$repo"
    exit 0
fi
if [[ "${1:-}" == --print-ext-root ]]; then
    printf '%s\n' "$GF2_EXT_ROOT"
    exit 0
fi
mkdir -p "$state"
log="$state/window.log"
queue="${GF2_WINDOW_QUEUE:-$here/queue.tsv}"

say() { printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >> "$log"; }
refuse_queue() {
    local message record
    message=$1
    record="$(date -u +%Y-%m-%dT%H:%M:%SZ) $message"
    printf '%s\n' "$record" >> "$log"
    printf '%s\n' "$record" >&2
}
validate_queue() {
    local line line_number=0 parsed_issue tabs issue rest worktree minutes command
    local -a errors=()

    while IFS= read -r line || [[ -n "$line" ]]; do
        ((line_number += 1))
        # A blank line holds only whitespace; a comment keeps the runner's
        # first-field rule.
        [[ "$line" =~ ^[[:space:]]*$ ]] && continue
        IFS=$'\t' read -r parsed_issue _ <<< "$line"
        [[ "$parsed_issue" == \#* ]] && continue

        case "$line" in
            '<<<<<<<'*|'|||||||'*|'======='*|'>>>>>>>'*)
                errors+=("queue refusal line=$line_number reason=conflict marker")
                continue
                ;;
        esac

        tabs=${line//$'\t'/}
        if (( ${#line} - ${#tabs} != 3 )); then
            errors+=("queue refusal line=$line_number reason=wrong field count")
            continue
        fi

        issue=${line%%$'\t'*}
        rest=${line#*$'\t'}
        worktree=${rest%%$'\t'*}
        rest=${rest#*$'\t'}
        minutes=${rest%%$'\t'*}
        command=${rest#*$'\t'}

        if [[ -z "${issue//[[:space:]]/}" || -z "${worktree//[[:space:]]/}" || -z "${command//[[:space:]]/}" ]]; then
            errors+=("queue refusal line=$line_number reason=wrong field count (empty required field)")
        elif [[ -z "$minutes" || "$minutes" == *[!0123456789]* ]]; then
            errors+=("queue refusal line=$line_number reason=non-numeric estimate")
        fi
    done < "$queue"

    if ((${#errors[@]} > 0)); then
        local error
        for error in "${errors[@]}"; do
            refuse_queue "$error"
        done
        refuse_queue "queue refused invalid_lines=${#errors[@]}"
        return 1
    fi
}

validate_queue || exit 1
load() { cut -d' ' -f1-3 "$LOADAVG"; }

# GF2_WINDOW_CLOCK names a file of whole seconds that stands in for the load
# wait's clock; its sleeps advance the file (testing).
now() { if [[ -n ${GF2_WINDOW_CLOCK:-} ]]; then cat "$GF2_WINDOW_CLOCK"; else echo "$SECONDS"; fi; }
pause() { if [[ -n ${GF2_WINDOW_CLOCK:-} ]]; then echo $(($(now) + $1)) >"$GF2_WINDOW_CLOCK"; else sleep "$1"; fi; }

wait_for_quiet_host() {
    local start one left
    start=$(now)
    bound_passed=0
    say "load wait start max=$LOAD_MAX bound_s=$LOAD_WAIT_MAX_S load=$(load)"
    while true; do
        one=$(cut -d' ' -f1 "$LOADAVG")
        if awk -v l="$one" -v m="$LOAD_MAX" 'BEGIN { exit !(l < m) }'; then
            say "load wait quiet after_s=$(($(now) - start)) load=$(load)"
            return
        fi
        if (($(now) - start >= LOAD_WAIT_MAX_S)); then
            bound_passed=1
            say "load wait bound passed after_s=$(($(now) - start)) load=$(load); starting anyway"
            return
        fi
        left=$((LOAD_WAIT_MAX_S - ($(now) - start)))
        pause "$((left < LOAD_POLL_S ? left : LOAD_POLL_S))"
    done
}

if [[ "${1:-}" == --load-wait-only ]]; then
    wait_for_quiet_host
    exit 0
fi
export GF2_BENCH_WINDOW=1

say "window start host=$(hostname) load=$(load) queue_sha256=$(sha256sum "$queue" | cut -d' ' -f1)"

# shellcheck source=dev/scripts/with-held-clock.sh
source "$here/../with-held-clock.sh"
clock_report() { say "$@"; }
trap 'clock_exit "$?" say "window end"' EXIT
clock_hold || exit $?

# The lock wrappers on main release the CCX1 locks when the wrapped command
# exits (jit:a387825e), so a compiler-cache server they spawned no longer keeps
# the locks held. A worktree that has not merged that fix still runs the old
# wrapper, under which such a server inherits the lock descriptors and blocks
# every later acquirer until it exits; and a server that idles out mid-window is
# respawned by the next cargo run, possibly under a lock. Replace any server
# that holds a lock descriptor or can idle out with one started here, outside
# every lock, that never idles out.
if command -v sccache > /dev/null; then
    for pid in $(pgrep -x sccache); do
        holds_lock=0
        for fd in "/proc/$pid/fd/"*; do
            case "$(readlink "$fd" 2> /dev/null)" in
                /tmp/gf2-ccx1.lock*) holds_lock=1 ;;
            esac
        done
        if [[ $holds_lock -eq 1 ]] \
            || ! tr '\0' '\n' < "/proc/$pid/environ" 2> /dev/null | grep -qx 'SCCACHE_IDLE_TIMEOUT=0'; then
            say "replacing sccache server pid=$pid (lock descriptor held or idle timeout set)"
            sccache --stop-server > /dev/null 2>&1 || kill "$pid"
        fi
    done
    SCCACHE_IDLE_TIMEOUT=0 sccache --start-server > /dev/null 2>&1 || true
    say "sccache servers: $(pgrep -x sccache | tr '\n' ' ')"
fi

run_job() { cd "$1" && exec bash -c "$2"; }

while IFS=$'\t' read -r issue worktree minutes command; do
    [[ -z "${issue// /}" || "$issue" == \#* ]] && continue
    key="$(printf '%s\t%s\t%s' "$issue" "$worktree" "$command" | sha256sum | cut -c1-16)"
    if [[ -e "$state/$key.done" ]]; then
        say "skip issue=$issue key=$key (done)"
        continue
    fi
    if [[ ! -d "$repo/$worktree" ]]; then
        say "missing issue=$issue key=$key worktree=$worktree"
        continue
    fi
    if ! under_cap "$minutes"; then
        say "defer issue=$issue key=$key est_min=$minutes (cap $MAX_EST_MIN)"
        continue
    fi
    wait_for_quiet_host
    marker=""
    [[ $bound_passed -eq 1 ]] && marker="load_bound_passed=1 "
    say "job start issue=$issue key=$key est_min=$minutes worktree=$worktree load=$(load) ${marker}command=$command"
    clock_run run_job "$repo/$worktree" "$command" >> "$state/$key.out" 2>&1 < /dev/null
    rc=$?
    say "job exit issue=$issue key=$key rc=$rc"
    if [[ $rc -eq 0 ]]; then
        : > "$state/$key.done"
    fi
done < "$queue"
