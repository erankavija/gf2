#!/usr/bin/env bash
set -euo pipefail
: "${GF2_EXT_ROOT:?set GF2_EXT_ROOT to the external staging root}"
root="$GF2_EXT_ROOT/47c1538f"
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
native="$root/native"
native_lto="$root/native-lto"
prefix="$native/prefix"
system_prefix="${GF2_SYSTEM_PREFIX:-$(pkg-config --variable=prefix flint)}"
blas_include="${GF2_BLAS_INCLUDE:-$(pkg-config --variable=includedir openblas)}"
blas_lib=$(pkg-config --variable=libdir openblas)
# Usage: stage-references.sh [system|native|native-lto]... (default: all three).
# A selected stage leaves the others' prefixes and clients untouched.
stages=("$@")
(( ${#stages[@]} )) || stages=(system native native-lto)
for stage in "${stages[@]}"; do
    case "$stage" in system|native|native-lto) ;; *) echo "unknown stage: $stage" >&2; exit 1 ;; esac
done
selected() { [[ " ${stages[*]} " == *" $1 "* ]]; }
# Preserve the extracted release sources. Builds and configure records are
# external artifacts; reruns reuse the build directories and make's dependencies.
mkdir -p "$native"
record="$native/configure-options.txt"
touch "$record"
# A rebuilt stage replaces its own configure records and keeps the others'.
for stage in native native-lto; do
    if selected "$stage"; then
        grep -vF "cd $root/$stage/build/" "$record" > "$record.tmp" || true
        mv "$record.tmp" "$record"
    fi
done
configure() {
    printf 'cd %q && ' "$PWD" >> "$record"
    printf '%q ' "$@" >> "$record"
    printf '\n' >> "$record"
    "$@"
}
build_flint() (
    local stage="$1" flags="$2"
    local build="$stage/build/flint-3.6.0"
    shift 2
    mkdir -p "$stage/build" "$stage/prefix"
    if [[ ! -d "$build" ]]; then
        cp -a "$root/src/flint-3.6.0" "$build"
    fi
    cd "$build"
    configure ./configure "--prefix=$stage/prefix" --enable-shared --disable-static \
        --enable-pthread --enable-assembly --enable-avx2 \
        "--with-blas-include=$blas_include" "--with-blas-lib=$blas_lib" \
        "$@" "CFLAGS=$flags" "CXXFLAGS=$flags"
    # fft_small is selected by configure's host/instruction tests, not a flag.
    if ! grep -q '^#define FLINT_HAVE_FFT_SMALL 1' src/flint-config.h; then
        echo "${stage##*/} FLINT configure did not enable fft_small" >&2
        exit 1
    fi
    make -j"${CARGO_BUILD_JOBS:-6}"
    make install
)
if selected native; then
    build_flint "$native" '-O3 -march=native'
    (
        if [[ ! -d "$native/build/ntl-11.6.0" ]]; then
            cp -a "$root/src/ntl-11.6.0" "$native/build/ntl-11.6.0"
        fi
        cd "$native/build/ntl-11.6.0/src"
        configure ./configure "PREFIX=$prefix" SHARED=on NATIVE=on \
            NTL_GMP_LIP=on "GMP_PREFIX=$system_prefix" NTL_GF2X_LIB=on "GF2X_PREFIX=$system_prefix" \
            NTL_THREADS=on NTL_THREAD_BOOST=on 'CXXFLAGS=-O3'
        make -j"${CARGO_BUILD_JOBS:-6}"
        make install
    )
    GF2_REFERENCE_PREFIX="$prefix" "$source_dir/build.sh" "$native/bin"
fi
if selected native-lto; then
    build_flint "$native_lto" '-O3 -march=native -funroll-loops' --enable-lto
    GF2_REFERENCE_PREFIX="$native_lto/prefix" "$source_dir/build.sh" --flint-only "$native_lto/bin"
fi
if selected system; then
    GF2_REFERENCE_PREFIX="${GF2_REFERENCE_PREFIX:-$system_prefix}" "$source_dir/build.sh" "$root/system/bin"
fi
