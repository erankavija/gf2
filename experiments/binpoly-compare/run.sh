#!/usr/bin/env bash
# Packed GF(2) characteristic and minimal polynomials against GAP, FFPACK,
# FLINT and NTL (@/issue/8398f25e).
#
# Usage:
#   run.sh stage
#   run.sh check    charpoly|minpoly ORDER [driver options]
#   run.sh indicate charpoly|minpoly ORDER [driver options]
#   run.sh window   charpoly|minpoly ORDER [driver options]
#
# `stage` builds the native arms into BINPOLY_STAGE (default
# $GF2_EXT_ROOT/8398f25e/stage). It links them against the system FLINT, NTL
# and FFLAS-FFPACK and against the native and native-LTO prefixes that
# experiments/gfpn-compare/ext/stage-references.sh installs under
# $GF2_EXT_ROOT/47c1538f. That script builds no LTO NTL, so `stage` also
# builds one from its NTL source into $GF2_EXT_ROOT/8398f25e/ntl-native-lto.
# Every compile and configure command goes to build-options.txt, and the
# executables' digests go to SHA256SUMS.
# `check` runs the qualification orders and one call per arm at ORDER and logs
# no time; the caller pins it. `window` and `indicate` build the driver, then
# run the timed unit. `window` pins it to GF2_CCX1_CPUS; its result is a stated
# one and needs a quiet host, which the caller arranges. `indicate` pins it to
# the indication CPUs and labels it an indication.
# Each unit appends to
# ${BINPOLY_COMPARE_OUT:-$GF2_EXT_ROOT/8398f25e/runs}/<mode>/<op>-<order>/execution.jsonl;
# a rerun with the same identity resumes it.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)
ext_root=${GF2_EXT_ROOT:-$(dirname "$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)")/.agents/ext}
stage=${BINPOLY_STAGE:-$ext_root/8398f25e/stage}
action=${1:?usage: run.sh stage | check OP ORDER | indicate OP ORDER | window OP ORDER}

# Runs a command and appends it to the build record `record`.
logged() {
    local file=${record:-$stage/build-options.txt}
    {
        printf 'cd %q && ' "$PWD"
        printf '%q ' "$@"
        printf '\n'
    } >>"$file"
    "$@"
}

# NTL 11.6.0, the pin stage-references.sh stages, configured like its native
# build and compiled and linked with -flto.
build_ntl_lto() (
    local lto=$1 source=$2
    test -d "$source" || { echo "missing NTL source $source" >&2; return 1; }
    mkdir -p "$lto/build"
    local record=$lto/build-options.txt
    : >"$record"
    if [[ ! -d $lto/build/ntl-11.6.0 ]]; then cp -a "$source" "$lto/build/ntl-11.6.0"; fi
    cd "$lto/build/ntl-11.6.0/src"
    logged ./configure "PREFIX=$lto/prefix" SHARED=on NATIVE=on NTL_GMP_LIP=on GMP_PREFIX=/usr \
        NTL_GF2X_LIB=on GF2X_PREFIX=/usr NTL_THREADS=on NTL_THREAD_BOOST=on \
        'CXXFLAGS=-O3 -march=native -flto' 'LDFLAGS=-flto'
    logged make -j"${CARGO_BUILD_JOBS:-2}"
    logged make install
)

build_native() {
    local name=$1 library=$2 prefix=$3 linked
    shift 3
    local args=(-std=c++17 -O3 -march=native -Wall -Wextra)
    if [[ $prefix != /usr ]]; then
        test -r "$prefix/lib/lib$library.so" || { echo "missing $prefix/lib/lib$library.so" >&2; return 1; }
        args+=(-isystem "$prefix/include" -L"$prefix/lib" "-Wl,-rpath,$prefix/lib")
    fi
    logged "${CXX:-c++}" "${args[@]}" "$@" "$here/ext/binpoly_arm.cpp" -l"$library" -lgmp -lm -o "$stage/$name"
    linked=$(ldd "$stage/$name" | awk -v lib="lib$library.so" 'index($1, lib) == 1 {print $3}')
    [[ $linked -ef $prefix/lib/lib$library.so ]] || { echo "$name links $linked" >&2; return 1; }
}

case "$action" in
stage)
    mkdir -p "$stage"
    : >"$stage/build-options.txt"
    system=$(pkg-config --variable=prefix flint)
    reference=$ext_root/47c1538f
    build_native flint-system flint "$system" -DUSE_FLINT
    build_native flint-native flint "$reference/native/prefix" -DUSE_FLINT
    build_native flint-native-lto flint "$reference/native-lto/prefix" -DUSE_FLINT
    build_native ntl-system ntl "$system" -DUSE_NTL
    build_native ntl-native ntl "$reference/native/prefix" -DUSE_NTL
    ntl_lto=$ext_root/8398f25e/ntl-native-lto
    if [[ ! -r $ntl_lto/prefix/lib/libntl.so ]]; then
        build_ntl_lto "$ntl_lto" "$reference/src/ntl-11.6.0"
    fi
    cat "$ntl_lto/build-options.txt" >>"$stage/build-options.txt"
    build_native ntl-native-lto ntl "$ntl_lto/prefix" -DUSE_NTL
    read -r -a ffpack <<<"$(pkg-config --cflags --libs fflas-ffpack givaro)"
    for carrier in float double int64_t int32_t; do
        logged "${CXX:-c++}" -std=c++17 -O3 -march=native -fopenmp -DCARRIER="$carrier" \
            "$here/ext/binpoly_arm.cpp" "${ffpack[@]}" -lopenblas -o "$stage/ffpack-$carrier"
    done
    {
        echo "flint $(pkg-config --modversion flint), ntl $(pkg-config --modversion ntl)," \
            "fflas-ffpack $(pkg-config --modversion fflas-ffpack), givaro $(pkg-config --modversion givaro)," \
            "$(${CXX:-c++} --version | head -n 1)"
    } >"$stage/versions.txt"
    (cd "$stage" && sha256sum -- flint-* ntl-* ffpack-* "$ntl_lto"/prefix/lib/libntl.so.* >SHA256SUMS)
    cat "$stage/versions.txt" "$stage/SHA256SUMS"
    ;;
check | indicate | window)
    operation=${2:?operation}
    order=${3:?order}
    shift 3
    label=check
    mode_args=()
    if [[ $action != check ]]; then
        # shellcheck source=experiments/common/comparison.sh
        source "$root/experiments/common/comparison.sh" "$action"
        label=$mode
        mode_args=(--mode "$mode")
    fi
    out=${BINPOLY_COMPARE_OUT:-$ext_root/8398f25e/runs}/$label/$operation-$order
    (cd "$root" && cargo build --locked --release -p binpoly-compare --quiet)
    target=$(cd "$root" && cargo metadata --format-version 1 --no-deps |
        python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    driver=(
        "$target/release/binpoly-compare" run --operation "$operation" --order "$order"
        --stage "$stage" --experiment "$here" --out "$out" "${mode_args[@]}" "$@"
    )
    if [[ $action == check ]]; then
        exec "${driver[@]}" --check
    fi
    comparison_exec "$root" group "${driver[@]}"
    ;;
*)
    echo "usage: run.sh stage | check OP ORDER | indicate OP ORDER | window OP ORDER" >&2
    exit 2
    ;;
esac
