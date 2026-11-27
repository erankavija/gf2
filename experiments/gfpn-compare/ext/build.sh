#!/usr/bin/env bash
set -euo pipefail
# GF2_REFERENCE_PREFIX names the FLINT/NTL installation to build against.
: "${GF2_REFERENCE_PREFIX:?name the reference installation prefix, e.g. /usr}"
if [[ $# != 1 ]]; then echo "usage: GF2_REFERENCE_PREFIX=<install-prefix> $0 <out-dir>" >&2; exit 1; fi
prefix=$(realpath "$GF2_REFERENCE_PREFIX")
mkdir -p "$1"
out=$(realpath "$1")
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
flags=(-O3 -march=native -Wall -Wextra -L"$prefix/lib" -Wl,-rpath,"$prefix/lib")
# GCC already treats /usr/include as a system directory; adding it with
# -isystem changes include_next ordering in the C++ standard headers.
if [[ "$prefix" != /usr ]]; then flags+=(-isystem "$prefix/include"); fi
"${CC:-cc}" -std=c11 "${flags[@]}" "$source_dir/flint_arm.c" -lflint -lmpfr -lgmp -lpthread -o "$out/flint_arm"
"${CXX:-c++}" -std=c++17 "${flags[@]}" "$source_dir/ntl_arm.cpp" -lntl -lgmp -lpthread -o "$out/ntl_arm"

# Dense LinBox/Givaro/FFLAS arms (system packages only).
if [[ "$prefix" == /usr ]]; then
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
