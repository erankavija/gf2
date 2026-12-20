#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 ]]; then
    echo "usage: $0 <staged-reference-root> <external-client-dir>" >&2
    exit 2
fi
root=$(realpath "$1")
mkdir -p "$2"
out=$(realpath "$2")
src=$(dirname "$(realpath "$0")")/flint.c
cc=${CC:-cc}
for build in system native native-lto; do
    prefix="$root/$build/prefix"
    if [[ $build == system ]]; then prefix=$(pkg-config --variable=prefix flint); fi
    flags=(-std=c11 -O3 -march=native -DNDEBUG -Wall -Wextra -Werror
           -isystem "$prefix/include" -L"$prefix/lib" "-Wl,-rpath,$prefix/lib")
    for repr in nmod fq_nmod fq_zech; do
        variant=()
        case $repr in
            nmod) variant=(-DPRIME) ;;
            fq_zech) variant=(-DZECH) ;;
        esac
        exe=$out/$build-$repr
        "$cc" "${flags[@]}" "${variant[@]}" "$src" -lflint -lmpfr -lgmp -lm -lpthread -o "$exe"
        {
            "$cc" --version
            printf '%q ' "$cc" "${flags[@]}" "${variant[@]}" -lflint -lmpfr -lgmp -lm -lpthread
            printf '\n'
            realpath "$prefix/lib/libflint.so"
        } >"$exe.build"
    done
done
