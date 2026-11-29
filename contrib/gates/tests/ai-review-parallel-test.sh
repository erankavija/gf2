#!/usr/bin/env bash
# Behavioral test for contrib/gates/ai-review.sh: reviews started together keep
# their own context, output and verdict. A stub reviewer stands in for the agent.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
COUNT=8

# The stub echoes the marker of the context it was given, waits so the runs
# overlap, and fails every third review.
cat >"$TMP/reviewer" <<'STUB'
#!/usr/bin/env bash
prompt=$(cat)
marker=$(grep -o 'marker-[0-9]*' <<<"$prompt" | head -1)
sleep 0.3
echo "reviewed $marker"
if (( ${marker#marker-} % 3 == 0 )); then echo "VERDICT: FAIL"; else echo "VERDICT: PASS"; fi
STUB
chmod +x "$TMP/reviewer"

pids=()
for i in $(seq 1 "$COUNT"); do
  printf '{"prompt": "review marker-%s", "issue": {"id": "issue-%s"}}\n' "$i" "$i" >"$TMP/context-$i.json"
  (
    rc=0
    JIT_CONTEXT_FILE="$TMP/context-$i.json" REVIEWER_AGENT="$TMP/reviewer" \
      "$ROOT/contrib/gates/ai-review.sh" >"$TMP/out-$i" 2>"$TMP/err-$i" || rc=$?
    echo "$rc" >"$TMP/rc-$i"
  ) &
  pids+=("$!")
done
wait "${pids[@]}"

fail() { echo "ai-review-parallel: FAIL: $*" >&2; exit 1; }
for i in $(seq 1 "$COUNT"); do
  want=0
  (( i % 3 == 0 )) && want=1
  [ "$(cat "$TMP/rc-$i")" = "$want" ] || fail "review $i exited $(cat "$TMP/rc-$i"), expected $want"
  grep -qx "reviewed marker-$i" "$TMP/out-$i" || fail "review $i lost its own output"
  [ "$(grep -c '^reviewed marker-' "$TMP/out-$i")" = 1 ] || fail "review $i holds another review's output"
done
echo "ai-review-parallel: ok"
