#!/usr/bin/env bash
set -euo pipefail

: "${GF2_EXT_ROOT:?set GF2_EXT_ROOT to the external staging root}"
root=$(realpath -m -- "$GF2_EXT_ROOT/c7113c5a")
if [[ -d "$root/prefix-native" && -d "$root/prefix-tuned" && -d "$root/prefix-conservative" ]]; then
    exit 0
fi

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source-path=SCRIPTDIR
source "$here/../common/stage-reference-prefix.sh"
stage_workspace "$root"
destination="$work/install"

stage_source "$work/gf2x" \
    https://gitlab.inria.fr/gf2x/gf2x/uploads/c46b1047ba841c20d1225ae73ad6e4cd/gf2x-1.3.0.tar.gz \
    9472cd651972a1de38e3c4c47697a86e0ecf19d7d33454d4bc2a62bc85841b59

build_profile() (
    local profile="$1" cflags="$2"
    local prefix="$root/prefix-$profile"
    [[ ! -d "$prefix" ]] || exit 0
    mkdir "$work/$profile"
    cd "$work/$profile"
    stage_install "$destination" "$work/gf2x/configure" "--prefix=$prefix" \
        --disable-static --enable-shared "CFLAGS=$cflags" \
        'CC_FOR_BUILD=gcc -std=gnu99 -Wno-implicit-function-declaration'
    stage_publish "$destination" "$prefix"
)

build_profile native '-O3 -march=native'
build_profile tuned '-O3 -march=x86-64-v3'
build_profile conservative '-O2'
