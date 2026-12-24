#!/usr/bin/env bash
set -euo pipefail

# Times gf2's GF(2^8) region and matrix-product routes, the byte-region API
# and the generic API over one-byte Gf256 elements, against ISA-L and M4RIE on
# identical inputs, and prints one row per cell with the host name.
#
# Usage: GF256_BASELINE_PREFIX=<install prefix> experiments/gf256-baselines/run.sh [--window]
#
# The prefix holds include/ and lib/ of ISA-L (libisal) and M4RIE (libm4rie,
# libm4ri). GF256_BASELINE_CORE is the core both arms run pinned
# to. The script builds both arms, then measures: with `--window` it re-runs
# itself pinned to one shared L3 group and labels the table a window
# measurement, which needs a quiet host the caller arranges; without the flag
# it labels the table an indication. Beside the host
# line it prints the SHA-256 of both measured executables and of the ISA-L
# and M4RIE libraries the reference arm loads. It exits 1 when
# the arms' outputs differ on a cell.

: "${GF256_BASELINE_PREFIX:?name the ISA-L and M4RIE install prefix}"
export GF256_BASELINE_PREFIX
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
kind=indicate window=()
if [[ "${1:-}" == --window ]]; then
  kind=window window=(--window)
  shift
fi
source "$root/experiments/common/comparison.sh" "$kind"
out="$root/target/gf256-baselines"

if [[ "${1:-}" != --measure ]]; then
  mkdir -p "$out"
  (cd "$root" && cargo build --locked --release -p gf256-baselines --quiet)
  cc -O2 -Wall -I"$GF256_BASELINE_PREFIX/include" -o "$out/arm" "$here/ext/arm.c" \
    -L"$GF256_BASELINE_PREFIX/lib" -lisal -lm4rie -lm4ri -Wl,-rpath,"$GF256_BASELINE_PREFIX/lib"
  cd "$root"
  comparison_exec "$root" self bash "$here/run.sh" "${window[@]}" --measure
fi

core=${GF256_BASELINE_CORE:-$(python3 "$root/experiments/common/bench_topology.py" core)}
{
echo "host $(hostname), $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //'), core $core, $mode, gf2 called from the main thread"
lib="$GF256_BASELINE_PREFIX/lib"
"$root/target/release/gf256-baselines" --digests "$out/arm" "$lib/libisal.so" "$lib/libm4rie.so" "$lib/libm4ri.so"

taskset -c "$core" "$root/target/release/gf256-baselines" >"$out/gf2.tsv"
taskset -c "$core" "$out/arm" >"$out/ext.tsv"

python3 -B - "$out/gf2.tsv" "$out/ext.tsv" <<'PY'
import re, sys

rows = {}
for path in sys.argv[1:]:
    for line in open(path):
        op, size, arm, metric, digest = line.rstrip("\n").split("\t")
        rows.setdefault((op, int(size)), []).append((arm, metric, digest))

def rate(metric):
    # GB/s for regions, Gmul-add/s for products: larger is faster.
    return float(re.findall(r"([\d.]+) G", metric)[-1])

failed = False
print(f"{'cell':<14} {'byte API':<28} {'generic Gf256':<28} {'gen/byte':<9} "
      f"{'fastest reference':<58} byte/ref")
for (op, size), arms in sorted(rows.items()):
    digests = {digest for _, _, digest in arms}
    if len(digests) != 1:
        failed = True
    byte = next(a for a in arms if "Gf2mField" in a[0])
    generic = next(a for a in arms if "Gf256" in a[0] and "Gf2mField" not in a[0])
    ref = max((a for a in arms if not a[0].startswith("gf2")), key=lambda a: rate(a[1]))
    status = "" if len(digests) == 1 else "  OUTPUTS DIFFER"
    print(f"{op + ' ' + str(size):<14} {byte[1]:<28} {generic[1]:<28} "
          f"{rate(generic[1]) / rate(byte[1]):<9.2f} {ref[0] + ': ' + ref[1]:<58} "
          f"{rate(byte[1]) / rate(ref[1]):.2f}{status}")
sys.exit(1 if failed else 0)
PY
} | tee "$out/table.txt"
