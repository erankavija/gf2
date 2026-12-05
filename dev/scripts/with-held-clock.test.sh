#!/usr/bin/env bash

fake_clock_tree() {
  local root=$1 cpu
  mkdir -p "$root/cpufreq/policy0" "$root/cpufreq/policy6"
  printf '0-3,6-11\n' >"$root/online"
  for cpu in 0 1 2 3 6 7 8 9 10 11; do
    mkdir "$root/cpu$cpu"
    if ((cpu < 6)); then
      ln -s ../cpufreq/policy0 "$root/cpu$cpu/cpufreq"
    else
      ln -s ../cpufreq/policy6 "$root/cpu$cpu/cpufreq"
    fi
  done
  for cpu in 0 6; do
    printf 'powersave\n' >"$root/cpufreq/policy$cpu/scaling_governor"
    printf '800000\n' >"$root/cpufreq/policy$cpu/scaling_min_freq"
    printf '4500000\n' >"$root/cpufreq/policy$cpu/scaling_max_freq"
  done
  printf 'balance_performance\n' >"$root/cpufreq/policy0/energy_performance_preference"
}

fake_clock_helper() {
  local script_dir=$1 tmp=$2
  sed -e "s|^cpufreq=.*|cpufreq=$tmp/cpu/cpufreq|" \
    -e "s|^state=.*|state=$tmp/clock.state|" "$script_dir/gf2-core-clock" >"$tmp/helper"
  chmod +x "$tmp/helper"
}

# Waits until file $1 exists, failing once its producer, PID $2 when given, has
# exited without it; the runner's limits end a wait that never resolves.
wait_for_file() {
  until [[ -e $1 ]]; do
    if [[ -n ${2:-} ]] && ! kill -0 "$2" 2>/dev/null; then
      [[ -e $1 ]] && return 0
      printf 'Producer %s exited before %s appeared\n' "$2" "$1" >&2
      return 1
    fi
    sleep 0.02
  done
}

[[ ${BASH_SOURCE[0]} == "$0" ]] || return 0
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
fake_clock_tree "$TMP/cpu"
fake_clock_helper "$HERE" "$TMP"
export GF2_CPUFREQ_ROOT="$TMP/cpu" GF2_CLOCK_HELPER="$TMP/helper"
unset GF2_CLOCK_UNHELD
clock="$HERE/with-held-clock.sh"
governor="$TMP/cpu/cpufreq/policy0/scaling_governor"

rc=0
# shellcheck disable=SC2016 # bash -c expands its own arguments
output=$("$clock" --cpus 0-3:2 bash -c '[[ $(cat "$1") == performance ]] || exit 99; exit 17' _ "$governor") || rc=$?
test "$rc" = 17
test "$output" = 'clock: cpus=0,2 governor=performance epp=balance_performance min_khz=800000 max_khz=4500000 held=yes'
test "$(cat "$governor")" = powersave
test ! -e "$TMP/clock.state"

output=$(printf 'input\n' | "$clock" cat)
grep -qx 'input' <<<"$output"
grep -qx 'clock: cpus=0,1,2,3 governor=performance epp=balance_performance min_khz=800000 max_khz=4500000 held=yes' <<<"$output"
grep -qx 'clock: cpus=6,7,8,9,10,11 governor=performance epp=unavailable min_khz=800000 max_khz=4500000 held=yes' <<<"$output"

refuses() {
  local reason=$1 helper=$2 output rc=0
  output=$(GF2_CLOCK_HELPER="$helper" "$clock" touch "$TMP/ran" 2>&1) || rc=$?
  test "$rc" = 4
  grep -Fq "$reason" <<<"$output"
  grep -Fq 'GF2_CLOCK_UNHELD=1' <<<"$output"
  test ! -e "$TMP/ran"
}

refuses 'helper not installed' "$TMP/absent"
refuses 'sudoers rule' false

cat >"$TMP/readback-helper" <<'EOF_HELPER'
#!/usr/bin/env bash
printf '%s\n' "$1" >>"$GF2_CPUFREQ_ROOT/actions"
EOF_HELPER
chmod +x "$TMP/readback-helper"
refuses 'policy not held on cpu0' "$TMP/readback-helper"
test "$(cat "$TMP/cpu/actions")" = $'hold\nrelease'

output=$(GF2_CLOCK_UNHELD=1 GF2_CLOCK_HELPER="$TMP/absent" "$clock" --cpus 0 true)
grep -qx 'clock: NOT held (GF2_CLOCK_UNHELD=1), policy as found' <<<"$output"
grep -qx 'clock: cpus=0 governor=powersave epp=balance_performance min_khz=800000 max_khz=4500000 held=no' <<<"$output"

# shellcheck disable=SC2016 # bash -c expands its own arguments
"$clock" bash -c 'touch "$1"; exec sleep infinity' _ "$TMP/ready" >"$TMP/signal.out" &
pid=$!
wait_for_file "$TMP/ready" "$pid"
kill -TERM "$pid"
rc=0
wait "$pid" || rc=$?
test "$rc" = 143
test "$(cat "$governor")" = powersave
test ! -e "$TMP/clock.state"

cat >"$TMP/pause-helper" <<'EOF_HELPER'
#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")"
./helper "$1"
if [[ $1 == hold ]]; then
  source "$CLOCK_TEST_FIXTURES"
  touch entered
  wait_for_file continue
fi
EOF_HELPER
chmod +x "$TMP/pause-helper"
CLOCK_TEST_FIXTURES="$HERE/with-held-clock.test.sh" GF2_CLOCK_HELPER="$TMP/pause-helper" \
  "$clock" touch "$TMP/ran" >"$TMP/acquiring.out" &
pid=$!
wait_for_file "$TMP/entered" "$pid"
kill -TERM "$pid"
touch "$TMP/continue"
rc=0
wait "$pid" || rc=$?
test "$rc" = 143
test ! -e "$TMP/ran"
test "$(cat "$governor")" = powersave
test ! -e "$TMP/clock.state"

# A call inside a held run takes its own count and prints the policy again.
# shellcheck disable=SC2016 # bash -c expands its own arguments
output=$("$clock" --cpus 0 "$clock" --cpus 0 bash -c 'head -n 1 "$1"' _ "$TMP/clock.state")
line='clock: cpus=0 governor=performance epp=balance_performance min_khz=800000 max_khz=4500000 held=yes'
test "$output" = "$line"$'\n'"$line"$'\n'2
test "$(cat "$governor")" = powersave
test ! -e "$TMP/clock.state"

# An inner call refuses once the outer hold is lost underneath it.
rc=0
# shellcheck disable=SC2016 # bash -c expands its own arguments
output=$("$clock" --cpus 0 bash -c 'printf "powersave\n" >"$1"; "$2" --cpus 0 touch "$3"' \
  _ "$governor" "$clock" "$TMP/ran-inner" 2>&1) || rc=$?
test "$rc" = 4
grep -Fq 'policy not held on cpu0 (governor=powersave)' <<<"$output"
test ! -e "$TMP/ran-inner"
test "$(cat "$governor")" = powersave
test ! -e "$TMP/clock.state"

# A failed restore fails a run whose command succeeded.
cat >"$TMP/stuck-helper" <<'EOF_HELPER'
#!/usr/bin/env bash
[[ $1 == hold ]] && exec "$(dirname "$0")/helper" hold
exit 5
EOF_HELPER
chmod +x "$TMP/stuck-helper"
rc=0
output=$(GF2_CLOCK_HELPER="$TMP/stuck-helper" "$clock" --cpus 0 true 2>&1) || rc=$?
test "$rc" = 5
grep -Fq 'helper failed to restore the saved policy' <<<"$output"
"$TMP/helper" release
test ! -e "$TMP/clock.state"

# On a terminal a signal to the wrapper reaches a descendant, one with a
# cleared environment included, and the policy stays held until it exits.
cat >"$TMP/descendant" <<'EOF_JOB'
#!/usr/bin/env bash
governor=$1 dir=$2
trap 'while [[ ! -e $dir/let-go ]]; do sleep 0.02; done; cat "$governor" >"$dir/seen"; exit 0' TERM
touch "$dir/descendant-ready"
while :; do sleep 0.02; done
EOF_JOB
chmod +x "$TMP/descendant"
# shellcheck disable=SC2016 # the inner shells expand their own arguments
script -qfec "bash -c 'echo \$\$ >\"$TMP/wrapper.pid\"; exec \"$clock\" --cpus 0 bash -c \"env -i \\\"$TMP/descendant\\\" \\\"$governor\\\" \\\"$TMP\\\" & wait\"'" \
  /dev/null >"$TMP/tty.out" 2>&1 </dev/null &
session=$!
wait_for_file "$TMP/descendant-ready" "$session"
kill -TERM "$(cat "$TMP/wrapper.pid")"
# The wrapper cannot release while the descendant waits here.
test "$(cat "$governor")" = performance
test -e "$TMP/clock.state"
touch "$TMP/let-go"
wait "$session" || true
test "$(cat "$TMP/seen")" = performance
test "$(cat "$governor")" = powersave
test ! -e "$TMP/clock.state"

echo "with-held-clock.test: ok"
