#!/usr/bin/env bash
# Runs a measurement pinned to its CPU set.
#
#   bench-pin.sh <command> [args...]
#
# GF2_CCX1_CPUS is a `taskset -c` CPU list and the only pinning configuration
# point. The default takes one thread per core in one shared L3 group within
# the inherited affinity. The command sees the list in GF2_CCX1_CPUS.
#
# Admission is the host's: the caller submits a measurement through whatever
# the host uses to keep it quiet. A full-host measurement runs its command
# directly.
set -euo pipefail

test "$#" -gt 0 || {
  echo "usage: $0 <command> [args...]" >&2
  exit 2
}
cpus=${GF2_CCX1_CPUS:-}
if [[ -z $cpus ]]; then
  root=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
  cpus=$(python3 "$root/experiments/common/bench_topology.py" group)
fi
export GF2_CCX1_CPUS="$cpus"
exec taskset -c "$cpus" "$@"
