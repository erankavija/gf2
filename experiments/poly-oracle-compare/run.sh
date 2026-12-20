#!/usr/bin/env bash
# Regenerates the polynomial comparator fixture against FLINT and NTL.
#
# Usage: run.sh <out-dir>, with <out-dir> outside the checkout. The directory
# receives the fixture, the arms' answers, the summary table and
# manifest.txt, which states every input by SHA-256 digest.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo=$(git -C "$here" rev-parse --show-toplevel)
if [[ $# != 1 ]]; then
    echo "usage: $0 <out-dir outside the checkout>" >&2
    exit 2
fi
mkdir -p "$1"
out=$(realpath "$1")
if [[ $out == "$repo" || $out == "$repo"/* ]]; then
    echo "run.sh: $out is inside the checkout" >&2
    exit 2
fi

cargo build --release --locked -p poly-oracle-compare --manifest-path "$repo/Cargo.toml"
target=$(cargo metadata --format-version 1 --no-deps --manifest-path "$repo/Cargo.toml" |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
fixture="$target/release/poly-oracle-compare"
read -r -a flint_flags <<< "$(pkg-config --cflags --libs flint)"
"${CC:-cc}" -std=c11 -O2 -Wall -Wextra "$here/ext/flint_arm.c" "${flint_flags[@]}" -o "$out/flint_arm"
"${CXX:-c++}" -std=c++17 -O2 -Wall -Wextra "$here/ext/ntl_arm.cpp" -lntl -lgmp -lpthread -o "$out/ntl_arm"

"$fixture" emit "$out"
"$out/flint_arm" < "$out/cases.txt" > "$out/flint.txt"
"$out/ntl_arm" < "$out/cases.txt" > "$out/ntl.txt"

# The shared objects each arm loads.
libraries() {
    ldd "$1" | awk -v pattern="$2" '$1 ~ pattern { print $3 }'
}
{
    echo "host $(hostname)"
    echo "flint $(pkg-config --modversion flint)"
    echo "ntl $(pkg-config --modversion ntl 2>/dev/null || echo unknown)"
    sha256sum "$out/cases.txt" "$fixture" "$out/flint_arm" "$out/ntl_arm" \
        "$(libraries "$out/flint_arm" '^libflint')" "$(libraries "$out/ntl_arm" '^libntl')"
} > "$out/manifest.txt"
status=0
"$fixture" check "$out" > "$out/summary.md" || status=$?
cat "$out/manifest.txt" "$out/summary.md"
exit "$status"
