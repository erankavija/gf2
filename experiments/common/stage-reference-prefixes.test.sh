#!/usr/bin/env bash
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export GF2_EXT_ROOT="$tmp/references" FIXTURE_LOG="$tmp/actions"
mkdir "$tmp/bin"
export PATH="$tmp/bin:$PATH"

cat > "$tmp/bin/curl" <<'STUB'
#!/usr/bin/env bash
printf 'archive %s\n' "${@: -1}" >> "$FIXTURE_LOG"
STUB
cat > "$tmp/bin/sha256sum" <<'STUB'
#!/usr/bin/env bash
grep -Eq '^[0-9a-f]{64}  .+$'
if [[ "${FAIL_DIGEST:-0}" == 1 ]]; then exit 1; fi
STUB
cat > "$tmp/bin/tar" <<'STUB'
#!/usr/bin/env bash
cat > "$2/configure" <<'CONFIGURE'
#!/usr/bin/env bash
printf 'configure %s %s\n' "$PWD" "$*" >> "$FIXTURE_LOG"
for arg; do
    case "$arg" in --prefix=*) echo "${arg#--prefix=}" > fixture-prefix ;; esac
done
CONFIGURE
chmod +x "$2/configure"
cp "$2/configure" "$2/autogen.sh"
STUB
cat > "$tmp/bin/make" <<'STUB'
#!/usr/bin/env bash
case "$1" in
    -j*) printf 'build %s\n' "$PWD" >> "$FIXTURE_LOG" ;;
    install)
        staged="${2#DESTDIR=}$(cat fixture-prefix)"
        mkdir -p "$staged/bin"
        printf '#!/bin/sh\necho NASM version 2.16.03\n' > "$staged/bin/nasm"
        chmod +x "$staged/bin/nasm"
        ;;
esac
STUB
cat > "$tmp/bin/nasm" <<'STUB'
#!/usr/bin/env bash
echo 'NASM version 2.16.01'
STUB
chmod +x "$tmp/bin/"*

gf256="$here/../gf256-baselines/stage-references.sh"
gf2x="$here/../clmul-compare/stage-references.sh"
: > "$FIXTURE_LOG"
if FAIL_DIGEST=1 "$gf256"; then
    echo 'a checksum mismatch must fail staging' >&2
    exit 1
fi
grep -q 'archive .*nasm-2.16.03' "$FIXTURE_LOG"
if grep -q '^configure ' "$FIXTURE_LOG"; then exit 1; fi
[[ ! -e "$GF2_EXT_ROOT/6c6b09b1/prefix" ]]

: > "$FIXTURE_LOG"
"$gf256"
[[ -d "$GF2_EXT_ROOT/6c6b09b1/prefix" ]]
[[ $(grep -c '^archive ' "$FIXTURE_LOG") == 4 ]]
grep -q 'configure .*M4RI_LIBS=-Wl,.*/lib/libm4ri\.so,--pop-state -Wl,-rpath,' "$FIXTURE_LOG"
grep -q 'configure .*CFLAGS=-O3 -march=native -fPIC' "$FIXTURE_LOG"

"$gf2x"
for profile in native tuned conservative; do
    [[ -d "$GF2_EXT_ROOT/c7113c5a/prefix-$profile" ]]
done
[[ $(grep -c '^archive .*gf2x-1.3.0' "$FIXTURE_LOG") == 1 ]]
grep -q 'configure .*prefix-native .*CFLAGS=-O3 -march=native' "$FIXTURE_LOG"
grep -q 'configure .*prefix-tuned .*CFLAGS=-O3 -march=x86-64-v3' "$FIXTURE_LOG"
grep -q 'configure .*prefix-conservative .*CFLAGS=-O2' "$FIXTURE_LOG"

: > "$FIXTURE_LOG"
"$gf256"
"$gf2x"
[[ ! -s "$FIXTURE_LOG" ]]

export GF2_EXT_ROOT="$tmp/existing-nasm"
sed -i 's/version 2.16.01/version 2.16.03/' "$tmp/bin/nasm"
"$gf256"
[[ $(grep -c '^archive ' "$FIXTURE_LOG") == 3 ]]
if grep -q 'archive .*nasm-' "$FIXTURE_LOG"; then exit 1; fi

: > "$FIXTURE_LOG"
export GF2_EXT_ROOT="$tmp/partial"
mkdir -p "$GF2_EXT_ROOT/c7113c5a/prefix-native" "$GF2_EXT_ROOT/c7113c5a/prefix-conservative"
"$gf2x"
[[ -d "$GF2_EXT_ROOT/c7113c5a/prefix-tuned" ]]
[[ $(grep -c '^configure ' "$FIXTURE_LOG") == 1 ]]
grep -q 'configure .*prefix-tuned ' "$FIXTURE_LOG"
