#!/usr/bin/env bash
# Stage the gf2 benchmarks and compile the native drivers in the pinned image.
# The dense driver needs the record of an accepted build, which is staged with it.
set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 || ! -x $2 || ($# == 3 && ! -x $3) ]]; then
    printf 'Usage: %s STAGE_DIR FIELDMATRIX_GEMM_EXE [FIELDMATRIX_DENSE_EXE]\n' "$0" >&2
    exit 2
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
stage=$1
rust=$2
if [[ $# == 3 ]]; then
    python3 -B "$here/../experiments/common/accepted_builds.py" "$3"
fi
tag=${GF2_BENCH_TAG:-gf2-bench:ref}
image=$(podman image inspect --format '{{.Id}}' "$tag")
mkdir -p "$stage"
cp "$rust" "$stage/fieldmatrix_gemm"
if [[ $# == 3 ]]; then
    cp "$3" "$stage/fieldmatrix_dense"
    cp "$3.build.json" "$stage/fieldmatrix_dense.build.json"
fi
cp "$here"/reference/{Makefile,*.h,*.c,*.cpp,comparison-primes.inc,comparison_primes.py} "$stage/"

podman run --rm --pull=never --network=none --userns=keep-id \
    --volume "$(realpath "$stage"):/work:Z" --workdir /work \
    --entrypoint /usr/bin/make "$image" -B dense_seed fflas_bench flint_bench linbox_bench \
    m4ri_bench m4rie_bench ntl_bench ntl_bitpoly_bench
printf '%s\n' "$image" > "$stage/image-id.txt"
