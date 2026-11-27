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

# Sparse reference arms (independent of the dense Givaro/LinBox clients).
sparse_flags=(-fopenmp -DDISABLE_COMMENTATOR)
sparse_libs=(-llinbox -lfflas -lffpack -lgivaro -lopenblas -lgmpxx -lgmp -lpthread)
"${CXX:-c++}" -std=c++17 "${flags[@]}" "${sparse_flags[@]}" "$source_dir/linbox_sparse_arm.cpp" "${sparse_libs[@]}" -o "$out/linbox_sparse_arm"
"${CXX:-c++}" -std=c++17 "${flags[@]}" "${sparse_flags[@]}" "$source_dir/fflas_sparse_arm.cpp" "${sparse_libs[@]}" -o "$out/fflas_sparse_arm"
"${CC:-cc}" -std=c11 "${flags[@]}" "$source_dir/flint_sparse_fallback.c" -lflint -lmpfr -lgmp -lpthread -o "$out/flint_sparse_fallback"
# End sparse reference arms.
