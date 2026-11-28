#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
cd "$root"
case "${1:-}" in
  indicate)
    for binary in gfpn-compare gfpn-gf2-arm gfpn-fixture; do
      [[ -x "$root/target/release/$binary" ]] || {
        echo "prebuilt binaries required: cargo build --release -p gfpn-compare" >&2
        exit 1
      }
    done
    ;;
  window)
    [[ "${GF2_BENCH_WINDOW:-}" == 1 ]] || {
      echo "window requires GF2_BENCH_WINDOW=1; queue this command in the benchmark window" >&2
      exit 1
    }
    if [[ "${GF2_GFPN_UNDER_LOCK:-}" != 1 ]]; then
      cargo build --locked --release -p gfpn-compare
      lookup=$(git ls-files -- ':(glob)**/repository_files.py')
      wrapper="$root/$(python3 "$root/$lookup" file ccx1-bench-flock.sh)"
      export GF2_GFPN_UNDER_LOCK=1
      exec "$wrapper" bash "$here/run.sh" "$@"
    fi
    ;;
  *)
    echo "usage: $0 indicate CELL [--budget one-core|core-set] [--deadline-s N] | window SNAPSHOT [--deadline-s N]" >&2
    exit 1
    ;;
esac
exec "$root/target/release/gfpn-compare" "$@"
