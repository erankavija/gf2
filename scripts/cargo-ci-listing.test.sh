#!/usr/bin/env bash
# Run with bash scripts/cargo-ci-listing.test.sh.
# A step listing issues no verdict and skips the target-provenance preflight;
# a run that selects a step refuses before that step when the preflight does.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A copy of scripts/ whose preflight always refuses and records its call.
cp -r "$ROOT/scripts" "$TMP/scripts"
cat >"$TMP/scripts/cargo-target-provenance.py" <<PY
import pathlib, sys
pathlib.Path("$TMP/preflight-calls").open("a").write("call\n")
print("REFUSED: seeded foreign artifact", file=sys.stderr)
sys.exit(1)
PY
export CARGO_CI_NO_SCCACHE=1

run() { # args... ; sets status and out
  status=0
  out=$(CARGO_CI_STEPS="$1" bash "$TMP/scripts/cargo-ci.sh" "${@:2}" 2>&1) || status=$?
}

for tier in "" --all; do
  rm -f "$TMP/preflight-calls"
  run '^$' ${tier:+"$tier"}
  [ "$status" = 0 ] || fail "listing ${tier:-light} exited $status: $out"
  grep -qF 'fmt: skipped by CARGO_CI_STEPS' <<<"$out" || fail "listing ${tier:-light} lacks fmt: $out"
  expected='runs under --all'
  if [ "$tier" = --all ]; then expected='skipped by CARGO_CI_STEPS'; fi
  grep -qF "i686-core-check: $expected" <<<"$out" || fail "missing i686 check in ${tier:-light}"
  [ ! -e "$TMP/preflight-calls" ] || fail "listing ${tier:-light} ran the preflight"
done
run '^$' --all
grep -qF 'doctest: skipped by CARGO_CI_STEPS' <<<"$out" || fail "--all listing lacks doctest: $out"

for filter in '' '^fmt$'; do
  rm -f "$TMP/preflight-calls"
  run "$filter"
  [ "$status" = 1 ] || fail "selecting run '$filter' exited $status: $out"
  grep -qF 'REFUSED' <<<"$out" || fail "selecting run '$filter' lacks the refusal: $out"
  grep -qE '✓ ' <<<"$out" && fail "a step ran before the refusal: $out"
  [ "$(wc -l <"$TMP/preflight-calls")" = 1 ] || fail "preflight must run once"
done

run '^i686-core-check$' --all
[ "$status" = 1 ] && grep -qF 'REFUSED' <<<"$out" || fail "i686 check bypassed the preflight"

# A selected step the host skips is still guarded. The copy has no ROCm
# crate, so the HIP clippy step is always host-skipped there.
rm -f "$TMP/preflight-calls"
run '^hip-crate-default-features-clippy$' --all
[ "$status" = 1 ] || fail "selected host-skipped step exited $status: $out"
grep -qF 'REFUSED' <<<"$out" || fail "selected host-skipped step lacks the refusal: $out"
echo "ok"
