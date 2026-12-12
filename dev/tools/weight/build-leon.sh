#!/usr/bin/env bash
# Build the pinned GUAVA kernels into a resident worker without copying them here.
set -euo pipefail
guava=$1
src=$guava/src/leon/src
worker=$(dirname "$0")/leon.c
test "$(sha256sum "$src/wtdist.c" | cut -d' ' -f1)" = \
    740cacc64143f5b49f3089e4a7bb352ed7ba2c24ccf8139b03adb6b19dfc1512
make -C "$guava" CFLAGS="-O3 -march=native" obj/libleon.a
# LP64 shifts need unsigned operands. The final Gray increment reads an
# unused basis slot, and the CLI leaves its popcount table for process exit.
{
    echo '#define main wtdist_cli'
    sed -e 's/codeWordToPack\[col\] <</(unsigned long)codeWordToPack[col] <</g' \
        -e 's/basis\([1234]\)\[35\]/basis\1[35] = {0}/g' \
        -e '/#include "swt.h"/,/^}/ { /^}/i\   free(onesCount);
        }' "$src/wtdist.c"
    echo '#undef main'
    cat "$worker"
} | cc -std=gnu17 -O3 -march=native -I"$src" -x c - -x none \
    "$guava/obj/libleon.a" -o "$2"
