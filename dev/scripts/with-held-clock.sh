#!/usr/bin/env bash
# Run a measurement with the performance policy held. SIGKILL cannot release it.

clock_report() { printf '%s\n' "$*"; }

clock_refuse() {
  clock_report "clock: refusing to measure: $*; set GF2_CLOCK_UNHELD=1 to run with the policy as found" >&2
  return 4
}

clock_value() {
  local value
  if IFS= read -r value 2>/dev/null <"$1" && [[ -n $value ]]; then
    printf '%s' "$value"
  else
    printf 'unavailable'
  fi
}

clock_policies() {
  local root=${GF2_CPUFREQ_ROOT:-/sys/devices/system/cpu} cpus=$1 held=$2
  local item first last stride cpu policy governor epp min max
  local list_pattern='[0-9]+(-[0-9]+(:[0-9]+)?)?'
  local -a ranges policies=()
  local -A seen=() lists=()

  if [[ -z $cpus ]] && ! read -r cpus 2>/dev/null <"$root/online"; then
    if [[ $held == yes ]]; then
      clock_refuse "cannot read online CPUs from $root/online"
      return 4
    fi
    clock_report 'clock: cpus=online governor=unavailable epp=unavailable min_khz=unavailable max_khz=unavailable held=no'
    return
  fi
  if [[ ! $cpus =~ ^$list_pattern(,$list_pattern)*$ ]]; then
    clock_refuse "invalid CPU list '$cpus'"
    return 4
  fi

  IFS=, read -r -a ranges <<<"$cpus"
  for item in "${ranges[@]}"; do
    [[ $item =~ ^([0-9]+)(-([0-9]+)(:([0-9]+))?)?$ ]]
    first=$((10#${BASH_REMATCH[1]}))
    last=$((10#${BASH_REMATCH[3]:-${BASH_REMATCH[1]}}))
    stride=$((10#${BASH_REMATCH[5]:-1}))
    if ((last < first || stride < 1)); then
      clock_refuse "invalid CPU range '$item'"
      return 4
    fi
    for ((cpu=first; cpu<=last; cpu+=stride)); do
      [[ ${seen[$cpu]:-} ]] && continue
      seen[$cpu]=1
      policy=$(realpath -e -- "$root/cpu$cpu/cpufreq" 2>/dev/null) || policy="$root/cpu$cpu/cpufreq"
      if [[ ! ${lists[$policy]:-} ]]; then
        policies+=("$policy")
        lists[$policy]=$cpu
      else
        lists[$policy]+=",$cpu"
      fi
    done
  done

  for policy in "${policies[@]}"; do
    governor=$(clock_value "$policy/scaling_governor")
    if [[ $held == yes && $governor != performance ]]; then
      clock_refuse "policy not held on cpu${lists[$policy]%%,*} (governor=$governor)"
      return 4
    fi
    epp=$(clock_value "$policy/energy_performance_preference")
    min=$(clock_value "$policy/scaling_min_freq")
    max=$(clock_value "$policy/scaling_max_freq")
    if [[ $held == yes && ( $min == unavailable || $max == unavailable ) ]]; then
      clock_refuse "cannot read the frequency range on cpu${lists[$policy]%%,*}"
      return 4
    fi
    clock_report "clock: cpus=${lists[$policy]} governor=$governor epp=$epp min_khz=$min max_khz=$max held=$held"
  done
}

# Prints the live processes of the terminal job.
clock_marked() {
  local environ pid
  for environ in /proc/[0-9]*/environ; do
    pid=${environ#/proc/}
    pid=${pid%/environ}
    if ((pid != $$ && pid != BASHPID)) && grep -zqxF -- "$clock_marker" "$environ" 2>/dev/null; then
      printf '%s\n' "$pid"
    fi
  done
}

clock_signal() {
  clock_signal_status=$2
  clock_signal_name=$1
  if ((clock_transition == 0)); then
    trap '' HUP INT TERM
    if [[ -n $clock_pid ]]; then
      if [[ $clock_target == -* ]]; then
        kill -s "$clock_signal_name" -- "$clock_target" 2>/dev/null || true
      else
        clock_marked | xargs -r kill -s "$clock_signal_name" -- 2>/dev/null || true
      fi
      wait "$clock_pid" || true
      # The policy stays held until every measured descendant has exited; a
      # job shell can exit before a nested wrapper finishes releasing.
      if [[ $clock_target == -* ]]; then
        while ps -eo pgid=,stat= | awk -v group="$clock_pid" '
          $1 == group && $2 !~ /^Z/ { live = 1 }
          END { exit !live }
        '; do
          sleep 0.02
        done
      else
        while [[ -n $(clock_marked) ]]; do
          sleep 0.02
        done
      fi
    fi
    exit "$clock_signal_status"
  fi
}

clock_ready() {
  clock_transition=0
  if ((clock_signal_status)); then
    clock_signal "$clock_signal_name" "$clock_signal_status"
  fi
}

clock_hold() {
  local cpus=${1:-} helper=/usr/local/sbin/gf2-core-clock output rc=0
  clock_acquired=0
  clock_pid=''
  clock_signal_status=0
  clock_transition=1
  trap 'clock_signal HUP 129' HUP
  trap 'clock_signal INT 130' INT
  trap 'clock_signal TERM 143' TERM

  if [[ ${GF2_CLOCK_UNHELD:-} == 1 ]]; then
    clock_ready
    clock_policies "$cpus" no || return
    clock_report 'clock: NOT held (GF2_CLOCK_UNHELD=1), policy as found'
    return
  fi

  if [[ -n ${GF2_CLOCK_HELPER:-} ]]; then
    if ! command -v -- "$GF2_CLOCK_HELPER" >/dev/null; then
      clock_refuse "helper not installed at $GF2_CLOCK_HELPER"
      return 4
    fi
    clock_helper=("$GF2_CLOCK_HELPER")
  else
    if [[ ! -x $helper ]]; then
      clock_refuse "helper not installed at $helper"
      return 4
    fi
    if ! command -v sudo >/dev/null; then
      clock_refuse 'sudo is unavailable'
      return 4
    fi
    clock_helper=(sudo -n "$helper")
  fi

  # Finish acquiring before acting on a signal to the wrapper.
  output=$(
    trap '' HUP INT TERM
    set -m
    "${clock_helper[@]}" hold </dev/null 2>&1 &
    wait "$!"
  ) || rc=$?
  if ((rc == 0)); then
    clock_acquired=1
  fi
  clock_ready
  if [[ -n $output ]]; then
    if ((rc == 0)); then
      clock_report "$output"
    else
      clock_report "$output" >&2
    fi
  fi
  if ((rc == 1)); then
    clock_refuse "sudoers rule absent or denied for $helper"
    return 4
  elif ((rc != 0)); then
    clock_refuse "helper failed to hold the policy (exit $rc)"
    return 4
  fi
  clock_policies "$cpus" yes
}

clock_run() {
  local monitor=$- rc=0
  clock_transition=1
  if [[ -t 0 ]]; then
    # Terminal reads require the foreground process group.
    set +m
    # It shares the wrapper's group, so an environment marker finds the job.
    clock_marker="GF2_CLOCK_RUN=$$-$RANDOM-$SECONDS"
    (trap - INT QUIT; export "${clock_marker?}"; "$@") <&0 &
    clock_pid=$!
    clock_target=$clock_pid
  else
    # Signal the whole job, including descendants.
    set -m
    "$@" <&0 &
    clock_pid=$!
    clock_target=-$clock_pid
  fi
  if [[ $monitor == *m* ]]; then set -m; else set +m; fi
  clock_ready
  wait "$clock_pid" || rc=$?
  clock_pid=''
  return "$rc"
}

clock_exit() {
  local rc=$1
  shift
  trap '' HUP INT TERM
  if ((${clock_acquired:-0})) && ! "${clock_helper[@]}" release; then
    clock_report 'clock: helper failed to restore the saved policy' >&2
    ((rc)) || rc=5
  fi
  if (($#)); then
    "$@"
  fi
  exit "$rc"
}

with_held_clock() {
  local cpus=''
  if [[ ${1:-} == --cpus && $# -ge 2 ]]; then
    cpus=$2
    shift 2
  fi
  if (($# == 0)) || [[ $1 == --cpus ]]; then
    printf 'usage: %s [--cpus <taskset-list>] <command> [args...]\n' "$0" >&2
    return 2
  fi
  trap 'clock_exit "$?"' EXIT
  clock_hold "$cpus" || return
  clock_run "$@"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
  set -uo pipefail
  with_held_clock "$@"
fi
