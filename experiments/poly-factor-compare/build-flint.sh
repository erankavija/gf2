#!/usr/bin/env bash
# Builds the nine FLINT clients into a directory it creates. An execution log
# names its clients by path and digest, so a rebuild takes a new directory.
set -euo pipefail

if [[ $# != 2 ]]; then
    echo "usage: $0 <staged-reference-root> <new-client-dir>" >&2
    exit 2
fi
root=$(realpath "$1")
if [[ -e $2 ]]; then
    echo "$2 exists, name a new client directory" >&2
    exit 2
fi
mkdir -p "$2"
out=$(realpath "$2")
trap 'rm -rf "$out"' ERR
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
