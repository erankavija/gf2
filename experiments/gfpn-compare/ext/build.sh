#!/usr/bin/env bash
set -euo pipefail
# GF2_REFERENCE_PREFIX names the FLINT/NTL installation to build against.
: "${GF2_REFERENCE_PREFIX:?name the reference installation prefix}"
flint_only=false
if [[ ${1:-} == --flint-only ]]; then
    flint_only=true
    shift
fi
if [[ $# != 1 ]]; then
    echo "usage: GF2_REFERENCE_PREFIX=<install-prefix> $0 [--flint-only] <out-dir>" >&2
    exit 1
fi
prefix=$(realpath "$GF2_REFERENCE_PREFIX")
system_prefix=$(realpath "$(pkg-config --variable=prefix flint)")
mkdir -p "$1"
out=$(realpath "$1")
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
flags=(-O3 -march=native -Wall -Wextra -L"$prefix/lib" -Wl,-rpath,"$prefix/lib")
# GCC already treats its system include directory specially; adding that same
# directory with -isystem changes include_next ordering in C++ headers.
if [[ "$prefix" != "$system_prefix" ]]; then flags+=(-isystem "$prefix/include"); fi
"${CC:-cc}" -std=c11 "${flags[@]}" "$source_dir/flint_arm.c" -lflint -lmpfr -lgmp -lpthread -o "$out/flint_arm"
if [[ $flint_only == true ]]; then exit 0; fi
"${CXX:-c++}" -std=c++17 "${flags[@]}" "$source_dir/ntl_arm.cpp" -lntl -lgmp -lpthread -o "$out/ntl_arm"

# Dense LinBox/Givaro/FFLAS arms (system packages only).
if [[ "$prefix" == "$system_prefix" ]]; then
    read -r -a m4rie_flags <<< "$(pkg-config --cflags --libs m4rie)"
    "${CC:-cc}" -std=c11 "${flags[@]}" "$source_dir/m4rie_arm.c" "${m4rie_flags[@]}" -o "$out/m4rie_arm"
    read -r -a dense_cflags <<< "$(pkg-config --cflags linbox fflas-ffpack givaro)"
    read -r -a dense_libs <<< "$(pkg-config --libs linbox fflas-ffpack givaro)"
    for configuration in sequential openmp; do
        dense_parallel=()
        if [[ "$configuration" == openmp ]]; then dense_parallel=(-fopenmp); fi
        for arm in givaro_dense linbox_toomcook; do
            "${CXX:-c++}" -std=c++17 "${flags[@]}" "${dense_parallel[@]}" \
                "${dense_cflags[@]}" "$source_dir/${arm}_arm.cpp" \
                "${dense_libs[@]}" -lopenblas -o "$out/${arm}_arm-$configuration"
        done
    done
fi
# End dense LinBox/Givaro/FFLAS arms.
# Sparse reference arms (independent of the dense Givaro/LinBox clients).
sparse_flags=(-fopenmp -DDISABLE_COMMENTATOR)
sparse_libs=(-llinbox -lfflas -lffpack -lgivaro -lopenblas -lgmpxx -lgmp -lpthread)
"${CXX:-c++}" -std=c++17 "${flags[@]}" "${sparse_flags[@]}" "$source_dir/linbox_sparse_arm.cpp" "${sparse_libs[@]}" -lntl -o "$out/linbox_sparse_arm"
"${CXX:-c++}" -std=c++17 "${flags[@]}" "${sparse_flags[@]}" "$source_dir/fflas_sparse_arm.cpp" "${sparse_libs[@]}" -o "$out/fflas_sparse_arm"
"${CC:-cc}" -std=c11 "${flags[@]}" "$source_dir/flint_sparse_fallback.c" -lflint -lmpfr -lgmp -lpthread -o "$out/flint_sparse_fallback"
# The same clients over the libraries' own parallel entries.
if [[ "$prefix" == "$system_prefix" ]]; then
    parallel=("${CXX:-c++}" -std=c++17 "${flags[@]}" "${sparse_flags[@]}" -DGFPN_PARALLEL_ENTRY)
    "${parallel[@]}" "$source_dir/linbox_sparse_arm.cpp" "${sparse_libs[@]}" -lntl -o "$out/linbox_sparse_arm-parallel"
    "${parallel[@]}" "$source_dir/fflas_sparse_arm.cpp" "${sparse_libs[@]}" -o "$out/fflas_sparse_arm-parallel"
fi
# End sparse reference arms.
