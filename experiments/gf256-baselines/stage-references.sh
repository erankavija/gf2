#!/usr/bin/env bash
set -euo pipefail

: "${GF2_EXT_ROOT:?set GF2_EXT_ROOT to the external staging root}"
root=$(realpath -m -- "$GF2_EXT_ROOT/6c6b09b1")
prefix="$root/prefix"
[[ ! -d "$prefix" ]] || exit 0

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source-path=SCRIPTDIR
source "$here/../common/stage-reference-prefix.sh"
stage_workspace "$root"
destination="$work/install"
cflags='-O3 -march=native -fPIC'

nasm_version=$(nasm -v 2>/dev/null || true)
if [[ ! "$nasm_version" =~ ^NASM\ version\ 2\.16\.03([[:space:]]|$) ]]; then
    stage_source "$work/nasm" \
        https://www.nasm.us/pub/nasm/releasebuilds/2.16.03/nasm-2.16.03.tar.xz \
        1412a1c760bbd05db026b6c0d1657affd6631cd0a63cddb6f73cc6d4aa616148
    (
        cd "$work/nasm"
        stage_install "$destination" ./configure "--prefix=$prefix"
    )
    export PATH="$destination$prefix/bin:$PATH"
fi

stage_source "$work/isa-l" https://github.com/intel/isa-l/archive/refs/tags/v2.32.1.tar.gz \
    d9f7179ab0e14a3db9b610fac22793854a1435e8423ec9ce07f4cbedc5f92f5e
(
    cd "$work/isa-l"
    ./autogen.sh
    stage_install "$destination" ./configure "--prefix=$prefix" --disable-static "CFLAGS=$cflags"
)

stage_source "$work/m4ri" https://github.com/malb/m4ri/releases/download/20260122/m4ri-20260122.tar.gz \
    7e033ca1fd36be8861e2f67d9d124c398fc0d830209bb0226462485876346404
(
    cd "$work/m4ri"
    stage_install "$destination" ./configure "--prefix=$prefix" --disable-static "CFLAGS=$cflags"
)

stage_source "$work/m4rie" https://github.com/malb/m4rie/releases/download/20250128/m4rie-20250128.tar.gz \
    96f1adafd50e6a0b51dc3aa1cb56cb6c1361ae7c10d97dc35c3fa70822a55bd7
(
    cd "$work/m4rie"
    # The linker records M4RI's soname and the final library directory.
    # Libtool would embed a staged -L in M4RIE's RUNPATH.
    m4ri_link="-Wl,--push-state,--no-as-needed,$destination$prefix/lib/libm4ri.so,--pop-state"
    stage_install "$destination" ./configure "--prefix=$prefix" --disable-static \
        "M4RI_CFLAGS=-I$destination$prefix/include" \
        "M4RI_LIBS=$m4ri_link -Wl,-rpath,$prefix/lib -lm" \
        "CFLAGS=$cflags"
)
stage_publish "$destination" "$prefix"
