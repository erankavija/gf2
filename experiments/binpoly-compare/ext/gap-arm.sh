#!/usr/bin/env bash
# GAP arm: `gap-arm.sh <operation> <fixture>`, or `gap-arm.sh version`, which
# prints `gap --version`, GAPInfo.Version and the distribution package when
# pacman knows it; GAP 4.16.1-1 reports GAPInfo.Version 4.16dev.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
gap=(gap -q -A -r --quitonbreak --norepl)
if [[ $# == 1 && $1 == version ]]; then
    gap --version </dev/null | head -n 1
    "${gap[@]}" -c 'Print("GAPInfo.Version ", GAPInfo.Version, "\n");' </dev/null
    if command -v pacman >/dev/null; then pacman -Q gap; fi
    exit 0
fi
[[ $# == 2 && $1 =~ ^(charpoly|minpoly)$ && $2 != *'"'* && $2 != *\\* ]] || {
    echo "usage: $0 charpoly|minpoly <fixture> | version" >&2
    exit 2
}
exec "${gap[@]}" -c "Read(\"$here/binpoly.g\"); BinaryMatrixArm(\"$1\", \"$2\");" </dev/null
