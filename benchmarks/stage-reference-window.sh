#!/usr/bin/env bash
# Stage the fieldmatrix benchmark and compile the native drivers in the pinned image.
set -euo pipefail

if [[ $# != 2 || ! -x $2 ]]; then
    printf 'Usage: %s STAGE_DIR FIELDMATRIX_GEMM_EXE\n' "$0" >&2
    exit 2
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
stage=$1
rust=$2
tag=${GF2_BENCH_TAG:-gf2-bench:ref}
image=$(podman image inspect --format '{{.Id}}' "$tag")
mkdir -p "$stage"
cp "$rust" "$stage/fieldmatrix_gemm"
cp "$here"/reference/{Makefile,*.h,*.c,*.cpp} "$stage/"

podman run --rm --pull=never --network=none --userns=keep-id \
    --volume "$(realpath "$stage"):/work:Z" --workdir /work \
    --entrypoint /usr/bin/make "$image" -B dense_seed fflas_bench flint_bench linbox_bench \
    m4ri_bench m4rie_bench ntl_bench
