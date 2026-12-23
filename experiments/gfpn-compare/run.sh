#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
cd "$root"
# One command for every timed gf2 executable, so each rebuild reproduces its digest.
build() {
  python3 -B "$root/experiments/common/timed_build.py" -p gfpn-compare --bins --example scaling-cell
}
if [[ "${1:-}" == build ]]; then
  build
  exit
fi
case "${1:-}" in
  start-check)
    # The CPU set of a window, which sets the worker count of its core-set units.
    source "$root/experiments/common/comparison.sh" window
    build
    comparison_exec "$root" group "$root/target/release/gfpn-compare" "$@"
    ;;
  indicate | window) source "$root/experiments/common/comparison.sh" "$1" ;;
  *)
    echo "usage: $0 build | indicate CELL [--budget one-core|core-set] [--deadline-s N] | window SNAPSHOT [--deadline-s N] | start-check [the options of window]" >&2
    exit 1
    ;;
esac
case $1 in
  indicate)
    snapshot=$mode
    for binary in gfpn-compare gfpn-gf2-arm gfpn-fixture; do
      [[ -x "$root/target/release/$binary" ]] || {
        echo "prebuilt binaries required: $0 build" >&2
        exit 1
      }
    done
    ;;
  window)
    snapshot=${2:-}
    if [[ "${GF2_GFPN_PINNED:-}" != 1 ]]; then
      build
      export GF2_GFPN_PINNED=1
      comparison_exec "$root" group bash "$here/run.sh" "$@"
    fi
    ;;
esac
base=${GF2_GFPN_COMPARE_OUT-$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/.agents/campaign-evidence/47c1538f}
comparison_report "$base/$snapshot/execution.jsonl" "$base/offgrid/snapshots/$snapshot/execution.jsonl" \
    -- "$root/target/release/gfpn-compare" "$@"
