#!/usr/bin/env bash
# Stage the square-product drivers: fieldmatrix_gemm and, per manifest line
# `label image`, m4ri_bench compiled in that image.
set -euo pipefail

if [[ $# -ne 3 || ! -f $2 || ! -x $3 ]]; then
    printf 'Usage: %s STAGE_DIR IMAGE_MANIFEST FIELDMATRIX_GEMM_EXE\n' "$0" >&2
    exit 2
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
stage=$1
mkdir -p "$stage"
cp "$3" "$stage/fieldmatrix_gemm"
while read -r label image; do
    [[ -n $label ]] || continue
    dir="$stage/$label"
    mkdir -p "$dir"
    cp "$here"/reference/{Makefile,m4ri_bench.c,rect_gemm.h,dense_cell_args.h,cell_args.h,seed_helpers.h,comparison-primes.inc} "$dir/"
    podman run --rm --pull=never --network=none --userns=keep-id \
        --volume "$(realpath "$dir"):/work:Z" --workdir /work \
        --entrypoint /usr/bin/make "$image" -B m4ri_bench
    printf '%s\n' "$image" > "$dir/image-id.txt"
done < "$2"
