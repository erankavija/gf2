#!/usr/bin/env bash
set -euo pipefail
: "${GF2_EXT_ROOT:?set GF2_EXT_ROOT to the external staging root}"
root="$GF2_EXT_ROOT/47c1538f"
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
native="$root/native"
prefix="$native/prefix"
system_prefix="${GF2_SYSTEM_PREFIX:-$(pkg-config --variable=prefix flint)}"
blas_include="${GF2_BLAS_INCLUDE:-$(pkg-config --variable=includedir openblas)}"
blas_lib=$(pkg-config --variable=libdir openblas)
mkdir -p "$native/build" "$prefix"
# Preserve the extracted release sources. Builds and configure records are
# external artifacts; reruns reuse the build directories and make's dependencies.
for release in flint-3.6.0 ntl-11.6.0; do
    if [[ ! -d "$native/build/$release" ]]; then
        cp -a "$root/src/$release" "$native/build/$release"
    fi
done
: > "$native/configure-options.txt"
configure() {
    printf 'cd %q && ' "$PWD" >> "$native/configure-options.txt"
    printf '%q ' "$@" >> "$native/configure-options.txt"
    printf '\n' >> "$native/configure-options.txt"
    "$@"
}
(
    cd "$native/build/flint-3.6.0"
    configure ./configure "--prefix=$prefix" --enable-shared --disable-static \
        --enable-pthread --enable-assembly --enable-avx2 \
        "--with-blas-include=$blas_include" "--with-blas-lib=$blas_lib" \
        'CFLAGS=-O3 -march=native' 'CXXFLAGS=-O3 -march=native'
    # fft_small is selected by configure's host/instruction tests, not a flag.
    if ! grep -q '^#define FLINT_HAVE_FFT_SMALL 1' src/flint-config.h; then
        echo 'native FLINT configure did not enable fft_small' >&2; exit 1
    fi
    make -j"${CARGO_BUILD_JOBS:-6}"
    make install
)
(
    cd "$native/build/ntl-11.6.0/src"
    configure ./configure "PREFIX=$prefix" SHARED=on NATIVE=on \
        NTL_GMP_LIP=on "GMP_PREFIX=$system_prefix" NTL_GF2X_LIB=on "GF2X_PREFIX=$system_prefix" \
        NTL_THREADS=on NTL_THREAD_BOOST=on 'CXXFLAGS=-O3'
    make -j"${CARGO_BUILD_JOBS:-6}"
    make install
)
GF2_REFERENCE_PREFIX="${GF2_REFERENCE_PREFIX:-$system_prefix}" "$source_dir/build.sh" "$root/system/bin"
GF2_REFERENCE_PREFIX="$prefix" "$source_dir/build.sh" "$native/bin"
