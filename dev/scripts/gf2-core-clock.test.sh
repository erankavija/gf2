#!/usr/bin/env bash
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# shellcheck source=dev/scripts/with-held-clock.test.sh
source "$HERE/with-held-clock.test.sh"
fake_clock_tree "$TMP/cpu"
fake_clock_helper "$HERE" "$TMP"
helper="$TMP/helper"
policy="$TMP/cpu/cpufreq/policy0"
state="$TMP/clock.state"

for args in '' unknown 'hold extra' 'release extra'; do
  read -r -a argv <<<"$args"
  rc=0
  output=$("$helper" "${argv[@]}" 2>&1) || rc=$?
  test "$rc" = 2
  grep -qi usage <<<"$output"
done

"$helper" release
"$helper" hold
test "$(cat "$policy/scaling_governor")" = performance
test "$(cat "$TMP/cpu/cpufreq/policy6/scaling_governor")" = performance
printf 'performance\n' >"$policy/energy_performance_preference"
"$helper" hold
"$helper" release
test "$(cat "$policy/scaling_governor")" = performance
test "$(cat "$policy/energy_performance_preference")" = performance
"$helper" release
test "$(cat "$policy/scaling_governor")" = powersave
test "$(cat "$policy/energy_performance_preference")" = balance_performance
test "$(cat "$TMP/cpu/cpufreq/policy6/scaling_governor")" = powersave
test ! -e "$state"

bash -c '"$1" hold && touch "$2" && exec sleep infinity' _ "$helper" "$TMP/ready" &
holder=$!
wait_for_file "$TMP/ready" "$holder"
kill -KILL "$holder"
wait "$holder" 2>/dev/null || true
test "$(head -n 1 "$state")" = 1
test "$(cat "$policy/scaling_governor")" = performance
"$helper" release
test ! -e "$state"

echo "gf2-core-clock.test: ok"
