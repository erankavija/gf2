#!/usr/bin/env bash
# Diagnostic runs of @/issue/ddb90ffb, the GF(2^8) square product against
# M4RIE at orders 1024-4096, and the go/no-go part `req01` of @/issue/49c91433
# under the rule of ddb90ffb's recommendation.
#
# Usage: gf256-gap.sh --list | build | PART. CPUS (a taskset list; one CPU for
# every part but `slot`) is required for every timed part. Each part writes
# its output, held-clock lines included, to
# $GF2_EXT_ROOT/ISSUE/runs/PART-<UTC time>.txt and echoes it, ISSUE being
# 49c91433 for `req01` and ddb90ffb otherwise. The reference parts read the
# staged images and drivers of @/issue/3d593744 from REF_STAGE (default
# $GF2_EXT_ROOT/3d593744). PROBE names the probe executable (default the
# checkout's release build). GF2_CLOCK_UNHELD=1 runs outside the benchmark
# window with the clock policy as found; such output is an indication.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
probe=${PROBE:-$root/target/release/examples/gf256-gap-probe}
tools="$here/gf256-gap-tools.py"
lookup=$(git -C "$root" ls-files -- ':(glob)**/repository_files.py')
held="$root/$(cd "$root" && python3 "$root/$lookup" file with-held-clock.sh)"
# Seeds of the scaling-cell fixtures, shared by M4RI and M4RIE.
SEED_A=12648430
SEED_B=12648431

# One gf2 probe call; WORKERS (default 1) Rayon threads.
g() {
  echo "## gf2 $*"
  RAYON_NUM_THREADS=${WORKERS:-1} timeout 110s "$held" --cpus "$CPUS" taskset -c "$CPUS" "$probe" "$@"
}

# perf stat over the probe's timed calls only, enabled through --control fifos.
counted() {
  local fifo
  fifo=$(mktemp -d "$out/fifo.XXXXXX")
  mkfifo "$fifo/ctl" "$fifo/ack"
  echo "## perf $*"
  RAYON_NUM_THREADS=1 PERF_CTL="$fifo/ctl" PERF_ACK="$fifo/ack" timeout 300s "$held" --cpus "$CPUS" \
    perf stat -x, -e cycles,instructions,L1-dcache-load-misses,l2_cache_req_stat.ls_rd_blk_c,ls_dmnd_fills_from_sys.int_cache,ls_dmnd_fills_from_sys.mem_io_local \
    -D -1 --control "fifo:$fifo/ctl,$fifo/ack" taskset -c "$CPUS" "$probe" "$@" 2>&1 | grep -v Events
  rm -r "$fifo"
}

# One reference driver call: reference LIB(m4ri|m4rie) BUILD MODULUS N CONFIG ITERS.
reference() {
  local lib=$1 build=$2 modulus=$3 n=$4 config=$5 iters=$6 image
  image=$(awk -v b="$build" '$1 == b {print $2}' "$ref/images.txt")
  echo "## $lib $build $n $config"
  "$held" --cpus "$CPUS" podman run --rm --pull=never --network=none --read-only -e OMP_NUM_THREADS=1 \
    -v "$ref/stage/$build/${lib}_bench:/${lib}_bench:ro" --entrypoint /usr/bin/taskset "$image" -c "$CPUS" \
    "/${lib}_bench" --rect-binary "$modulus" "$n" "$n" "$n" "$SEED_A" "$SEED_B" \
    --rect-config "$config" --warmup 1 --iters "$iters"
}

part=${1:?usage: gf256-gap.sh --list | build | PART}
case "$part" in
  --list)
    echo "build: cargo build of the probe (untimed)"
    echo "counters: perf counts of gf2 gemm and the block kernel at strides n, n+64, n+256; orders 1024-4096, two rounds"
    echo "binary: gf2 BitMatrix product and test-support Strassen against M4RI auto, then the serial sliced route"
    echo "routes: same-condition M4RIE sliced Karatsuba against gf2 default, sliced and Winograd routes, two rounds"
    echo "leaf: gf2 BitMatrix product and table schedules against M4RI auto and m4rm on four builds, two rounds"
    echo "tiled: gf2 M4RM against the eight-bit-table product at 16-word tiles, four chunks per slab"
    echo "blm: M4RIE sliced Karatsuba, sliced-blm-direct and sliced-blm-djb on four builds, two rounds"
    echo "thp: anonymous huge-page backing of the probe during a 4096 block run"
    echo "slot: multi-worker slot (CPUS a list, workers 1, 6, 12; under 290 s)"
    echo "req01: closure screen, then three rounds of the selected M4RIE reference, the serial sliced route, M4RI auto and the BitMatrix product at 2048 and 4096, and the sliced route and default gemm at 1024; reduced to the go/no-go verdict"
    exit 0
    ;;
  build)
    cargo build --release -p gfpn-compare --example gf256-gap-probe
    exit 0
    ;;
esac
: "${CPUS:?CPUS names the taskset list}"
ref=${REF_STAGE:-${GF2_EXT_ROOT:?GF2_EXT_ROOT names the measurement root}/3d593744}
issue=ddb90ffb
[[ $part == req01 ]] && issue=49c91433
out="${GF2_EXT_ROOT:?GF2_EXT_ROOT names the measurement root}/$issue/runs"
mkdir -p "$out"
log="$out/$part-$(date -u +%Y%m%dT%H%M%SZ).txt"
exec > >(tee "$log") 2>&1
echo "## part=$part cpus=$CPUS probe_sha256=$(sha256sum "$probe" | cut -d' ' -f1)"
first=${CPUS%%[,-]*}
echo "## l3_group_busy $(python3 "$tools" busy "$first")"
case "$part" in
  counters)
    for _ in 1 2; do for n in 1024 2048 4096; do
      r=$((n == 1024 ? 5 : (n == 2048 ? 3 : 1)))
      counted auto "$n" "$r"
      for pad in 0 64 256; do counted block "$n" 256 1024 "$pad" "$r"; done
    done; done ;;
  binary)
    for n in 1024 2048 4096; do
      r=$((n == 4096 ? 3 : 5))
      counted binary "$n" "$r"
      for leaf in 512 1024; do ((leaf < n)) && counted strassen "$n" "$leaf" "$r"; done
      for b in default m4ri-l2-256k m4ri-nosse2; do reference m4ri "$b" 2 "$n" auto 3; done
    done
    for n in 1024 2048 4096; do for leaf in 0 1024; do ((leaf < n)) && counted sliced "$n" "$leaf" 2; done; done ;;
  routes)
    for _ in 1 2; do
      reference m4rie m4ri-l2-256k 285 1024 sliced-karatsuba 5; g auto 1024 5; g sliced 1024 0 3
      reference m4rie m4ri-l2-256k 285 2048 sliced-karatsuba 3; g auto 2048 3; g sliced 2048 0 3
      g win 2048 1025 3; g win 2048 513 3
      reference m4rie m4ri-nosse2 285 4096 sliced-karatsuba 2; g auto 4096 1; g sliced 4096 0 1
      reference m4rie m4ri-nosse2 285 4096 auto 1
    done
    g win 4096 1025 1; g win 4096 513 1 ;;
  leaf)
    for _ in 1 2; do for n in 1024 2048 4096; do
      r=$((n == 4096 ? 3 : 5))
      g binary "$n" "$r"
      for geometry in 6:4 7:4 8:4 6:8 7:8 8:8; do g sched "$n" "${geometry%:*}" "${geometry#*:}" "$r"; done
      for b in default m4ri-nosse2 m4ri-l2-256k m4ri-l2-1m; do
        reference m4ri "$b" 2 "$n" auto 5; reference m4ri "$b" 2 "$n" m4rm 5
      done
    done; done ;;
  tiled)
    for n in 1024 2048 4096; do
      r=$((n == 4096 ? 3 : 5))
      g binary "$n" "$r"; TILE_W=16 TILE_D=4 g tiled "$n" "$r"
    done ;;
  blm)
    for _ in 1 2; do for n in 2048 4096; do
      for b in default m4ri-nosse2 m4ri-l2-256k m4ri-l2-1m; do
        for c in sliced-karatsuba sliced-blm-direct sliced-blm-djb; do reference m4rie "$b" 285 "$n" "$c" 3; done
      done
    done; done ;;
  thp)
    RAYON_NUM_THREADS=1 taskset -c "$CPUS" "$probe" block 4096 256 1024 64 3 >/dev/null &
    pid=$!
    while kill -0 "$pid" 2>/dev/null; do
      grep -E '^(Anonymous|AnonHugePages)' "/proc/$pid/smaps_rollup" 2>/dev/null | tr '\n' ' ' && echo
      sleep 2
    done
    wait "$pid"
    cat /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag ;;
  slot)
    start=$SECONDS
    for n in 2048 4096; do
      r=$((n == 2048 ? 3 : 2))
      for w in 1 6 12; do
        ((SECONDS - start < 270)) || { echo "## stopped at 270 s"; exit 0; }
        WORKERS=$w g auto "$n" "$r"
        PBLOCK=1 WORKERS=$w g block "$n" 256 1024 64 "$r"
        PSLICED=1 WORKERS=$w g sliced "$n" 0 "$r"
      done
    done
    echo "## elapsed_s=$((SECONDS - start))" ;;
  req01)
    # The screen's selection is fixed before the first round.
    screen=$(for n in 2048 4096; do for b in default m4ri-nosse2 m4ri-l2-256k m4ri-l2-1m; do
      for c in sliced-karatsuba sliced-blm-direct; do reference m4rie "$b" 285 "$n" "$c" 3; done
    done; done 2>&1)
    selection=$(python3 "$tools" screen <<<"$screen")
    raw="${log%.txt}-raw.txt"
    {
      printf '%s\n%s\n' "$screen" "$selection"
      for round in 1 2 3; do
        echo "## round $round"
        while read -r _ n b c _; do
          reference m4rie "$b" 285 "$n" "$c" 3
          g sliced "$n" 0 3
          reference m4ri "$b" 2 "$n" auto 3
          g binary "$n" 3
        done <<<"$selection"
        g sliced 1024 0 3
        g auto 1024 3
      done
    } 2>&1 | tee "$raw"
    python3 "$tools" req01 "$raw" ;;
  *) echo "unknown part $part; see --list" >&2; exit 2 ;;
esac
