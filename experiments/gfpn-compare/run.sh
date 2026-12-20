#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
cd "$root"
source "$root/experiments/common/comparison.sh" "${1:-}"
case "${1:-}" in
  indicate)
    snapshot=$mode
    for binary in gfpn-compare gfpn-gf2-arm gfpn-fixture; do
      [[ -x "$root/target/release/$binary" ]] || {
        echo "prebuilt binaries required: cargo build --release -p gfpn-compare" >&2
        exit 1
      }
    done
    ;;
  window)
    [[ $mode == window ]] || {
      echo "window requires GF2_BENCH_WINDOW=1; queue this command in the benchmark window" >&2
      exit 1
    }
    snapshot=${2:-}
    if [[ "${GF2_GFPN_UNDER_LOCK:-}" != 1 ]]; then
      cargo build --locked --release -p gfpn-compare
      export GF2_GFPN_UNDER_LOCK=1
      comparison_exec "$root" group bash "$here/run.sh" "$@"
    fi
    ;;
  *)
    echo "usage: $0 indicate CELL [--budget one-core|core-set] [--deadline-s N] | window SNAPSHOT [--deadline-s N]" >&2
    exit 1
    ;;
esac
base=${GF2_GFPN_COMPARE_OUT-$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/.agents/campaign-evidence/47c1538f}
comparison_report "$base/$snapshot/execution.jsonl" "$base/offgrid/snapshots/$snapshot/execution.jsonl" \
    -- "$root/target/release/gfpn-compare" "$@"
