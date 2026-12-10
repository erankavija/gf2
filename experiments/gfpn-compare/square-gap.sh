#!/usr/bin/env bash
# Diagnostic runs of @/issue/fe1ad18b, GF(2^m) square products against M4RIE.
#
# Usage: square-gap.sh PART [ARGS...]. CPUS (taskset list) is required for
# every timed part; output goes to stdout. `square-gap.sh --list` prints the
# parts. Parts that time take one held-clock wrapper per process.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
probe="$root/target/release/examples/square-gap-probe"
lookup=$(git -C "$root" ls-files -- ':(glob)**/repository_files.py')
held="$root/$(cd "$root" && python3 "$root/$lookup" file with-held-clock.sh)"

# Square-product seeds (A, B) per order, shared by both sides at every degree.
SEEDS='64 13428542715040001011 12207273274375569134
256 5527355168089186407 2030519912445758592
1024 17888813142123533133 12276619003015771648'
# SQUARE_GAP_ORDERS (e.g. '64') and SQUARE_GAP_MODULI narrow a smoke run.
SEEDS=$(grep -E "^(${SQUARE_GAP_ORDERS:-64|256|1024}) " <<<"$SEEDS")
# Decimal moduli of degrees 2-8, as the probe instantiates them.
MODULI=${SQUARE_GAP_MODULI:-7 11 19 37 67 131 285}
# Routes at least 40 times the quartic slot minimum at that order.
SKIP_256='naive add-naive'
SKIP_1024='naive add-naive strassen-17 add-strassen-17'

probe_run() {
  RAYON_NUM_THREADS=1 timeout 110s "$held" --cpus "${mask:-$CPUS}" taskset -c "${mask:-$CPUS}" "$probe" "$@"
}
logged() { echo "args=$*"; probe_run "$@"; }

# One container runs every route of every cell SAMPLES times, interleaved.
m4rie() {
  local driver=${1:?m4rie DRIVER IMAGE BUILD} image=${2:?image id} build=${3:?build label}
  local dir name
  dir=$(cd "$(dirname "$driver")" && pwd)
  name=$(basename "$driver")
  # shellcheck disable=SC2016 # the inner script expands its own arguments
  "$held" --cpus "$CPUS" podman run --rm --pull=never --network=none --read-only --timeout 290 \
    --mount "type=bind,src=$dir,target=/qualified,ro" --env OMP_NUM_THREADS=1 \
    --entrypoint /usr/bin/taskset "$image" -c "$CPUS" /bin/sh -c '
      driver=/qualified/$1 build=$2 samples=$3 moduli=$4 seeds=$5 skip256=$6 skip1024=$7
      routes=$("$driver" --rect-config-list)
      s=1
      while [ "$s" -le "$samples" ]; do
        for modulus in $moduli; do
          echo "$seeds" | while read -r n a b; do
            skip=""; [ "$n" = 256 ] && skip=$skip256; [ "$n" = 1024 ] && skip=$skip1024
            for route in $routes; do
              case " $skip " in *" $route "*) continue ;; esac
              status=0
              row=$(timeout 15s "$driver" --rect-binary "$modulus" "$n" "$n" "$n" "$a" "$b" \
                --rect-config "$route" --warmup 1 --iters 1) || status=$?
              printf "%s\t%s\t%s\t%s\t%s\t%s\t%s\n" "$build" "$s" "$modulus" "$n" "$route" "$status" "$row"
            done
          done
        done
        s=$((s + 1))
      done' sh "$name" "$build" "${SAMPLES:-7}" "$MODULI" "$SEEDS" "$SKIP_256" "$SKIP_1024"
}

part=${1:?usage: square-gap.sh --list | build | PART [ARGS...]}
shift
case "$part" in
  --list)
    echo "build: cargo build of the probe and of fieldmatrix_gemm (untimed)"
    echo "m4rie DRIVER IMAGE BUILD: every M4RIE route at degrees 2-8, orders 64/256/1024, SAMPLES (7) interleaved"
    echo "gf2: gf2 default route at degrees 2-8, orders 64/256/1024, seeds as m4rie"
    echo "grid candidates blocks profiles confirm recheck paired-check octic criterion"
    echo "nj-grid pack-scan group-grid packed-grid other: recorded diagnostic sweeps"
    ;;
  build)
    cargo build --release -p gfpn-compare --example square-gap-probe
    cargo bench -p gf2-core --bench fieldmatrix_gemm --no-run
    ;;
  m4rie) m4rie "$@" ;;
  gf2)
    for degree in {2..8}; do
      while read -r n a b; do
        PROBE_SEED_A=$a PROBE_SEED_B=$b probe_run auto "$degree" "$n"
      done <<<"$SEEDS"
    done
    ;;
  grid) for d in {2..8}; do for n in 64 256 1024; do probe_run auto "$d" "$n"; done; done ;;
  candidates) for n in 256 1024; do for m in admit forced binary native sliced; do probe_run "$m" 4 "$n"; done; done ;;
  blocks)
    for n in 256 1024; do for depth in 32 64 128 256; do for width in 128 256 1024; do
      ((width > n)) && continue
      echo "depth=$depth width=$width"; probe_run block 4 "$n" "$depth" "$width"
    done; done; done ;;
  profiles)
    for n in 256 1024; do
      RAYON_NUM_THREADS=1 valgrind --tool=callgrind --cache-sim=yes --I1=32768,8,64 --D1=32768,8,64 \
        --LL=524288,8,64 --collect-atstart=no '--toggle-collect=*gemm_block_avx2_unchecked*' \
        --callgrind-out-file="${OUT:?OUT directory}/cg-$n.out" "$probe" profile 4 "$n"
    done ;;
  confirm)
    # CONFIRM_MASKS lists one taskset mask per pass.
    for mask in ${CONFIRM_MASKS:?masks per pass}; do for n in 256 1024; do
      echo "affinity=$mask"
      logged auto 4 "$n"; logged admit 4 "$n"; logged forced 4 "$n"
      logged packed 4 "$n" r8d8p1; logged packed 4 "$n" r8d8p0; logged native 4 "$n"
      logged sliced 4 "$n"; logged binary 4 "$n"; logged block 4 "$n" 64 256; logged block 4 "$n" 256 1024
    done; done ;;
  recheck)
    for _ in 1 2 3; do
      for n in 256 1024; do
        logged auto 4 "$n"; logged forced 4 "$n"; logged packed 4 "$n" w16d8
        ((n == 1024)) && logged tile 4 "$n" 256 32768
        logged native 4 "$n"; logged sliced 4 "$n"
      done
      PROBE_SEED_A=17288899968106584123 PROBE_SEED_B=18374567709687957802 logged auto 8 256
      PROBE_SEED_A=12648430 PROBE_SEED_B=12648431 logged auto 8 1024
    done ;;
  paired-check)
    for _ in 1 2 3; do for n in 256 1024; do
      logged auto 4 "$n"; logged packed 4 "$n" r8d8p1; logged forced 4 "$n"
    done; done ;;
  octic)
    # Seeds of the archived M4RIE octic auto-route rows and of @/issue/5efce4b2.
    while read -r n a b; do
      echo "seed_a=$a seed_b=$b"; PROBE_SEED_A=$a PROBE_SEED_B=$b probe_run auto 8 "$n"
    done <<'CELLS'
64 12780262654461442454 11551042804143384711
256 17288899968106584123 18374567709687957802
1024 12648430 12648431
CELLS
    ;;
  criterion)
    bench=$(find "$root/target/release/deps" -type f -executable -name 'fieldmatrix_gemm-*' -print -quit)
    for shape in 64x64x64 256x256x256 1024x1024x1024 1024x1024x32; do
      RAYON_NUM_THREADS=1 timeout 110s "$held" --cpus "$CPUS" taskset -c "$CPUS" "$bench" \
        --bench "^gemm_rect/Gf2m4_0x13/Gf2m4_0x13/${shape}$" --noplot \
        --warm-up-time 0.15 --measurement-time 0.3 --sample-size 10
    done ;;
  nj-grid)
    for n in 1024 256; do for cols in 64 128 256 512; do ((cols > n)) && continue
      for kib in 8 16 32 64 128 256; do echo "cols=$cols kib=$kib"; probe_run tile 4 "$n" "$cols" "$((1024 * kib))"; done
    done; done ;;
  pack-scan)
    for w in 8 16 32 4; do for depth in 1 2 4 8 16 32; do for pair in 0 1; do
      echo "r${w}d${depth}p${pair}"; probe_run packed 4 1024 "r${w}d${depth}p${pair}"
    done; done; done ;;
  group-grid)
    for n in 1024 256; do
      for v in w8d8g6 w8d8g7 w8d4g8 w8d8g8 w4d4g8 w4d8g8 w4d8g6 w8d4g6 w8d8g4 w8d16g5 w4d4g5 w16d4g7 w16d4g6; do
        echo "$v"; probe_run group 4 "$n" "$v"
      done
    done ;;
  packed-grid)
    for n in 256 1024; do
      for v in w16d8 w16d16 w32d8 w32d16 w64d8 pair4d8 pair8d4 pair8d8 pair16d4; do
        [[ $n == 256 && $v == w[36]* ]] && continue
        echo "$v"; probe_run packed 4 "$n" "$v"
      done
    done ;;
  other)
    for n in 256 1024; do for v in g2 g3 g4 g3w4 g3w16; do
      [[ $v == g3w16 && $n == 256 ]] || logged tower 4 "$n" "$v"
    done; done
    for thresh in 129 257 513; do logged win 4 1024 "$thresh"; done ;;
  *) echo "unknown part $part; see --list" >&2; exit 2 ;;
esac
