#!/usr/bin/env bash
# Tests window scheduling and the clock lifecycle with fake load and cpufreq.
#
# Usage:
#   ./dev/scripts/bench-window/run-window.test.sh
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# shellcheck source=dev/scripts/with-held-clock.test.sh
source "$HERE/../with-held-clock.test.sh"
fake_clock_tree "$TMP/cpu"
fake_clock_helper "$HERE/.." "$TMP"
export GF2_CPUFREQ_ROOT="$TMP/cpu" GF2_CLOCK_HELPER="$TMP/helper"
export GF2_CCX1_LOCK="$TMP/lock"
unset GF2_CLOCK_UNHELD

# Runs the wait with fake load $1 on a fake clock and prints the window log it
# wrote; the clock advances only by the wait's sleeps.
run_wait() {
  local name=$1 one=$2 bound=${3:-2} poll=${4:-1}
  printf '%s 2.00 3.00 1/100 4242\n' "$one" >"$TMP/$name.loadavg"
  echo 1000 >"$TMP/$name.clock"
  GF2_WINDOW_CLOCK="$TMP/$name.clock" \
  GF2_WINDOW_STATE="$TMP/$name" GF2_WINDOW_LOADAVG="$TMP/$name.loadavg" \
    GF2_WINDOW_LOAD_MAX=1.0 GF2_WINDOW_LOAD_WAIT_MAX_S=$bound GF2_WINDOW_LOAD_POLL_S=$poll \
    "$HERE/run-window.sh" --load-wait-only
  cat "$TMP/$name/window.log"
}

reject() {
  local name=$1 pattern=$2 got=$3
  if grep -Eq "$pattern" <<<"$got"; then
    printf 'run-window.test: %s: unexpected line matching /%s/ in:\n%s\n' "$name" "$pattern" "$got" >&2
    exit 1
  fi
}

expect() {
  local name=$1 pattern=$2 got=$3
  grep -Eq "$pattern" <<<"$got" || {
    printf 'run-window.test: %s: no line matching /%s/ in:\n%s\n' "$name" "$pattern" "$got" >&2
    exit 1
  }
}

# A quiet host starts at once, and neither case opens the window.
quiet=$(run_wait quiet 0.40)
expect quiet 'load wait start max=1\.0 bound_s=2 load=0\.40 2\.00 3\.00$' "$quiet"
expect quiet 'load wait quiet after_s=0 load=0\.40 2\.00 3\.00$' "$quiet"
reject quiet 'bound passed|window start' "$quiet"

# A host that stays loaded is polled until the bound, then the job starts.
loaded=$(run_wait loaded 3.50)
expect loaded 'load wait start max=1\.0 bound_s=2 load=3\.50 2\.00 3\.00$' "$loaded"
expect loaded 'load wait bound passed after_s=2 load=3\.50 2\.00 3\.00; starting anyway$' "$loaded"
reject loaded 'load wait quiet|window start' "$loaded"

# A poll interval that does not divide the bound stops at the bound.
capped=$(run_wait capped 3.50 1 5)
# The capped sleep is the one second left, not the five-second poll.
[[ $(cat "$TMP/capped.clock") == 1001 ]] || { echo "run-window.test: capped: clock $(cat "$TMP/capped.clock")" >&2; exit 1; }
expect capped 'load wait bound passed after_s=1 load=3\.50 2\.00 3\.00; starting anyway$' "$capped"

# Stub sccache and pgrep keep the host's compiler-cache servers untouched.
prepare_window() {
  local name=$1 queue=$2 one=$3
  mkdir -p "$TMP/$name" "$TMP/stub"
  printf '#!/bin/sh\nexit 0\n' >"$TMP/stub/sccache"
  printf '#!/bin/sh\nexit 0\n' >"$TMP/stub/pgrep"
  chmod +x "$TMP/stub/sccache" "$TMP/stub/pgrep"
  printf '%s 2.00 3.00 1/100 4242\n' "$one" >"$TMP/$name.loadavg"
  printf '%b' "$queue" >"$TMP/$name.queue"
}
run_window() {
  local name=$1 queue=$2 one=$3 bound=${4:-10} rc=0
  prepare_window "$name" "$queue" "$one"
  PATH="$TMP/stub:$PATH" GF2_WINDOW_STATE="$TMP/$name" GF2_WINDOW_LOADAVG="$TMP/$name.loadavg" \
    GF2_WINDOW_QUEUE="$TMP/$name.queue" GF2_WINDOW_LOAD_MAX=1.0 \
    GF2_WINDOW_LOAD_WAIT_MAX_S=$bound GF2_WINDOW_LOAD_POLL_S=1 \
    "$HERE/run-window.sh" || rc=$?
  cat "$TMP/$name/window.log"
  return "$rc"
}
assert_queue_refused() {
  local name=$1 queue=$2 rc=0 expected_count log
  shift 2
  expected_count=$#
  prepare_window "$name" "$queue" 0.40
  if PATH="$TMP/stub:$PATH" GF2_WINDOW_STATE="$TMP/$name" GF2_WINDOW_LOADAVG="$TMP/$name.loadavg" \
      GF2_WINDOW_QUEUE="$TMP/$name.queue" GF2_WINDOW_LOAD_MAX=1.0 \
      GF2_WINDOW_LOAD_WAIT_MAX_S=10 GF2_WINDOW_LOAD_POLL_S=1 \
      "$HERE/run-window.sh" >"$TMP/$name.stdout" 2>"$TMP/$name.stderr"; then
    rc=0
  else
    rc=$?
  fi
  [[ $rc -ne 0 ]] || {
    printf 'run-window.test: %s: malformed queue was accepted\n' "$name" >&2
    exit 1
  }
  log=$(cat "$TMP/$name/window.log")
  expect "$name" "queue refused invalid_lines=$expected_count" "$log"
  expect "$name" "queue refused invalid_lines=$expected_count" "$(cat "$TMP/$name.stderr")"
  local expected
  for expected in "$@"; do
    expect "$name" "queue refusal $expected" "$log"
    expect "$name" "queue refusal $expected" "$(cat "$TMP/$name.stderr")"
  done
  cmp -s "$TMP/$name/window.log" "$TMP/$name.stderr" || {
    printf 'run-window.test: %s: stderr did not match the refusal log\n' "$name" >&2
    exit 1
  }
  reject "$name" 'window start|job start' "$log"
  [[ -z $(find "$TMP/$name" -name '*.done' -print -quit) ]] || {
    printf 'run-window.test: %s: malformed queue wrote a done marker\n' "$name" >&2
    exit 1
  }
  test ! -e "$TMP/$name.ran"
}
# The load-wait and job lifecycle records of a log, in order, as one line.
lifecycle() {
  grep -oE 'job (start|exit) issue=[a-z]+|load wait (start|quiet|bound passed)|skip issue=[a-z]+' <<<"$1" | tr '\n' ',' || true
}
equals() {
  local name=$1 want=$2 got=$3
  if [[ $got != "$want" ]]; then
    printf 'run-window.test: %s: got %s, expected %s\n' "$name" "$got" "$want" >&2
    exit 1
  fi
}

# Queue validation completes before the first valid row can run.
assert_queue_refused conflict \
  $'a\t.\t1\ttouch '"$TMP"'/conflict.ran\n<<<<<<< HEAD\n||||||| parent of 1234567\n=======\n>>>>>>> topic\n' \
  'line=2 reason=conflict marker' 'line=3 reason=conflict marker' \
  'line=4 reason=conflict marker' 'line=5 reason=conflict marker'
assert_queue_refused three-fields \
  $'a\t.\t1\ttouch '"$TMP"'/three-fields.ran\nb\t.\t1\n' \
  'line=2 reason=wrong field count'
assert_queue_refused empty-fields \
  $'a\t.\t1\ttouch '"$TMP"'/empty-fields.ran\n\t.\t1\ttrue\nb\t\t1\ttrue\nc\t.\t1\t\n' \
  'line=2 reason=wrong field count \(empty required field\)' \
  'line=3 reason=wrong field count \(empty required field\)' \
  'line=4 reason=wrong field count \(empty required field\)'
assert_queue_refused blank-first-field \
  $'a\t.\t1\ttouch '"$TMP"'/blank-first-field.ran\n  \t.\t1\ttrue\n  \t.\n' \
  'line=2 reason=wrong field count \(empty required field\)' \
  'line=3 reason=wrong field count'
assert_queue_refused estimate-suffix \
  $'a\t.\t1\ttouch '"$TMP"'/estimate-suffix.ran\nb\t.\t5m\ttrue\n' \
  'line=2 reason=non-numeric estimate'
assert_queue_refused estimate-name \
  $'a\t.\t1\ttouch '"$TMP"'/estimate-name.ran\nb\t.\tx\ttrue\n' \
  'line=2 reason=non-numeric estimate'

# The tracked queue is validated in place. A negative cap defers every
# nonnegative estimate, so this check does not run any queued command.
mkdir -p "$TMP/committed" "$TMP/stub"
printf '%s 2.00 3.00 1/100 4242\n' 0.40 >"$TMP/committed.loadavg"
rc=0
PATH="$TMP/stub:$PATH" GF2_WINDOW_STATE="$TMP/committed" GF2_WINDOW_LOADAVG="$TMP/committed.loadavg" \
  GF2_WINDOW_QUEUE="$HERE/queue.tsv" GF2_WINDOW_MAX_EST_MIN=-1 \
  "$HERE/run-window.sh" >"$TMP/committed.stdout" 2>"$TMP/committed.stderr" || rc=$?
equals committed-queue 0 "$rc"
committed_log=$(cat "$TMP/committed/window.log")
reject committed-queue 'queue refusal|queue refused|job start' "$committed_log"
deferred=$(grep -c ' defer issue=' <<<"$committed_log" || true)
[[ $deferred -gt 0 ]] || {
  printf 'run-window.test: committed queue had no deferred rows\n' >&2
  exit 1
}

# Comments and blank lines are ignored, and valid jobs keep their order and
# existing start-line keys without a queue-validation success record.
req3=$(run_window req3 \
  $'# heading\n\na\t.\t1\tprintf a >> '"$TMP"'/req3.order\n\n# second comment\nb\t.\t1\tprintf b >> '"$TMP"'/req3.order\nc\t.\t1\tprintf c >> '"$TMP"'/req3.order\n' \
  0.40)
equals req3-order abc "$(cat "$TMP/req3.order")"
equals req3-lifecycle \
  'load wait start,load wait quiet,job start issue=a,job exit issue=a,load wait start,load wait quiet,job start issue=b,job exit issue=b,load wait start,load wait quiet,job start issue=c,job exit issue=c,' \
  "$(lifecycle "$req3")"
for issue in a b c; do
  key=$(printf '%s\t%s\t%s' "$issue" . "printf $issue >> $TMP/req3.order" | sha256sum | cut -c1-16)
  expect req3 "job start issue=$issue key=$key est_min=1 worktree=\\. load=0\\.40 2\\.00 3\\.00 command=printf $issue >> $TMP/req3.order$" "$req3"
done
reject req3 'queue refusal|queue refused' "$req3"

# Job a leaves the host loaded and quiets it once the runner waits for job b,
# and the runner starts job b only after that. The bound lies beyond the test:
# the quiet load decides the wait.
# shellcheck disable=SC2016 # the script body expands $1 and $2 when it runs
printf '%s\n' '#!/usr/bin/env bash' \
  'printf "3.50 2.00 3.00 1/100 4242\n" >"$1"' \
  '(until (( $(grep -c "load wait start" "$2") >= 2 )); do sleep 0.02; done' \
  ' printf "0.40 2.00 3.00 1/100 4242\n" >"$1") >/dev/null 2>&1 &' >"$TMP/settle.sh"
between=$(run_window between "a\t.\t1\tbash $TMP/settle.sh $TMP/between.loadavg $TMP/between/window.log\nb\t.\t1\ttrue\n" 0.40 86400)
equals between 'load wait start,load wait quiet,job start issue=a,job exit issue=a,load wait start,load wait quiet,job start issue=b,job exit issue=b,' "$(lifecycle "$between")"
expect between 'load wait start max=1\.0 bound_s=86400 load=3\.50 2\.00 3\.00$' "$between"
expect between 'load wait quiet after_s=[0-9]+ load=0\.40 2\.00 3\.00$' "$between"
reject between 'bound passed|load_bound_passed' "$between"

# A job that starts after the bound passed says so in its start line, before the command.
stuck=$(run_window stuck "a\t.\t1\ttrue\n" 3.50 0)
expect stuck 'load wait bound passed after_s=[0-9]+ load=3\.50 2\.00 3\.00; starting anyway$' "$stuck"
expect stuck 'job start issue=a key=[0-9a-f]{16} est_min=1 worktree=\. load=3\.50 2\.00 3\.00 load_bound_passed=1 command=true$' "$stuck"

# A skipped job triggers no wait; the next job waits once.
key=$(printf '%s\t%s\t%s' a . true | sha256sum | cut -c1-16)
mkdir -p "$TMP/skipped" && : >"$TMP/skipped/$key.done"
skipped=$(run_window skipped "a\t.\t1\ttrue\nb\t.\t1\ttrue\n" 0.40)
equals skipped 'skip issue=a,load wait start,load wait quiet,job start issue=b,job exit issue=b,' "$(lifecycle "$skipped")"

# The estimate cap admits jobs up to its value; 0 lifts it.
cap_check() {
  local want=$1 cap=$2 minutes=$3 got=runs
  GF2_WINDOW_MAX_EST_MIN=$cap "$HERE/run-window.sh" --cap-check "$minutes" || got=deferred
  if [[ $got != "$want" ]]; then
    printf 'run-window.test: cap %s, estimate %s: %s, expected %s\n' "$cap" "$minutes" "$got" "$want" >&2
    exit 1
  fi
}
cap_check runs 5 5
cap_check deferred 5 6
cap_check runs 0 60
cap_check runs 60 60
cap_check deferred 20 60

# External inputs resolve under the window's repository root unless overridden,
# and no queue command finds them relative to its worktree's depth.
# An unsupported argument list is refused before the window opens.
for args in --bogus '--print-root extra' --cap-check '--load-wait-only --cap-check 5'; do
  mkdir -p "$TMP/badargs"
  rc=0
  # shellcheck disable=SC2086 # split the argument list on purpose
  GF2_WINDOW_STATE="$TMP/badargs" "$HERE/run-window.sh" $args >"$TMP/badargs.stdout" 2>"$TMP/badargs.stderr" || rc=$?
  equals "badargs $args" 2 "$rc"
  expect "badargs $args" '^usage: run-window\.sh ' "$(cat "$TMP/badargs.stderr")"
  [[ ! -e "$TMP/badargs/window.log" ]] || {
    printf 'run-window.test: badargs %s: window log written\n' "$args" >&2
    exit 1
  }
done
root=$("$HERE/run-window.sh" --print-root)
ext=$(env -u GF2_EXT_ROOT "$HERE/run-window.sh" --print-ext-root)
[[ $ext == "$root/.agents/ext" ]] || {
  printf 'run-window.test: default external-input root %s, expected %s\n' "$ext" "$root/.agents/ext" >&2
  exit 1
}
ext=$(GF2_EXT_ROOT="$TMP/ext" "$HERE/run-window.sh" --print-ext-root)
[[ $ext == "$TMP/ext" ]] || {
  printf 'run-window.test: GF2_EXT_ROOT override gave %s\n' "$ext" >&2
  exit 1
}
reject queue '^[^#].*\.\./' "$(cat "$HERE/queue.tsv")"

# The follower's status word comes from the runner's window.log alone.
status_of() {
  local name=$1 want=$2 got
  got=$(GF2_WINDOW_STATE="$TMP/$name" "$HERE/follow-window.sh" --print-status)
  if [[ $got != "$want" ]]; then
    printf 'run-window.test: follower status for %s: %s, expected %s\n' "$name" "$got" "$want" >&2
    exit 1
  fi
}
mkdir -p "$TMP/fw-none" "$TMP/fw-open" "$TMP/fw-ended" "$TMP/fw-second"
status_of fw-none idle
printf '2026-01-01T00:00:00Z window start host=h\n' >"$TMP/fw-open/window.log"
status_of fw-open open
printf '2026-01-01T00:00:00Z window start host=h\n2026-01-01T00:01:00Z window end\n' >"$TMP/fw-ended/window.log"
status_of fw-ended ended
printf '2026-01-01T00:00:00Z window start\n2026-01-01T00:01:00Z window end\n2026-01-02T00:00:00Z window start\n' >"$TMP/fw-second/window.log"
status_of fw-second open
# Command text in job records never counts as a lifecycle record.
mkdir -p "$TMP/fw-cmd-open" "$TMP/fw-cmd-ended"
printf '2026-01-01T00:00:00Z window start host=h\n2026-01-01T00:00:01Z job start issue=x key=k command=echo window end\n' >"$TMP/fw-cmd-open/window.log"
status_of fw-cmd-open open
printf '2026-01-01T00:00:00Z window start\n2026-01-01T00:01:00Z window end\n2026-01-01T00:01:01Z job start issue=x key=k command=echo window start\n' >"$TMP/fw-cmd-ended/window.log"
status_of fw-cmd-ended ended
# No default unit name remains in the follower.
reject follower 'systemctl|GF2_WINDOW_UNIT|gf2-bench-window' "$(cat "$HERE/follow-window.sh")"

cat >"$TMP/observe-clock" <<'EOF'
#!/usr/bin/env bash
set -eu
cd "$(dirname "$GF2_CPUFREQ_ROOT")"
printf '%s count=%s governor=%s\n' "$1" "$(head -n 1 clock.state)" \
  "$(cat cpu/cpufreq/policy0/scaling_governor)" >>trace
EOF
cat >"$TMP/trace-helper" <<'EOF'
#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")"
if [[ $1 == release && ${CLOCK_TEST_NESTED:-} == 1 ]]; then
  source "$CLOCK_TEST_FIXTURES"
  touch releasing
  wait_for_file continue-release
fi
./helper "$1"
if [[ -f clock.state ]]; then
  ./observe-clock "$1"
else
  printf '%s restored=%s\n' "$1" "$(cat cpu/cpufreq/policy0/scaling_governor)" >>trace
fi
EOF
chmod +x "$TMP/observe-clock" "$TMP/trace-helper"
nested=$(GF2_CLOCK_HELPER="$TMP/trace-helper" run_window nested \
  "a\t.\t1\tdev/scripts/ccx1-bench-flock.sh --full-host $TMP/observe-clock nested\nb\t.\t1\t$TMP/observe-clock last\n" 0.40)
equals nested $'hold count=1 governor=performance\nhold count=2 governor=performance\nnested count=2 governor=performance\nrelease count=1 governor=performance\nlast count=1 governor=performance\nrelease restored=powersave' "$(cat "$TMP/trace")"
expect nested 'clock: cpus=0,1,2,3 governor=performance epp=balance_performance min_khz=800000 max_khz=4500000 held=yes$' "$nested"
expect nested 'job exit issue=b .* rc=0$' "$nested"
status_of nested ended
test ! -e "$TMP/clock.state"

rc=0
refused=$(GF2_CLOCK_HELPER=false run_window refused "a\t.\t1\ttouch $TMP/ran\n" 0.40) || rc=$?
equals refused 4 "$rc"
expect refused 'clock: refusing to measure: sudoers rule.*GF2_CLOCK_UNHELD=1' "$refused"
reject refused 'job start' "$refused"
test ! -e "$TMP/ran"
status_of refused ended

override=$(GF2_CLOCK_HELPER=false GF2_CLOCK_UNHELD=1 run_window override \
  "a\t.\t1\ttouch $TMP/ran\n" 0.40)
expect override 'governor=powersave .* held=no$' "$override"
expect override 'clock: NOT held \(GF2_CLOCK_UNHELD=1\), policy as found$' "$override"
test -e "$TMP/ran"

rm -- "$TMP/trace"
cat >"$TMP/signal-job" <<'EOF'
#!/usr/bin/env bash
touch "$(dirname "$0")/ready"
exec sleep infinity
EOF
chmod +x "$TMP/signal-job"
prepare_window signal \
  "a\t.\t1\tCLOCK_TEST_NESTED=1 dev/scripts/ccx1-bench-flock.sh --full-host $TMP/signal-job && true\nb\t.\t1\ttouch $TMP/next\n" 0.40
PATH="$TMP/stub:$PATH" GF2_WINDOW_STATE="$TMP/signal" GF2_WINDOW_LOADAVG="$TMP/signal.loadavg" \
  CLOCK_TEST_FIXTURES="$HERE/../with-held-clock.test.sh" GF2_CLOCK_HELPER="$TMP/trace-helper" \
  GF2_WINDOW_QUEUE="$TMP/signal.queue" GF2_WINDOW_MAX_EST_MIN=0 "$HERE/run-window.sh" &
window=$!
wait_for_file "$TMP/ready" "$window"
kill -TERM "$window"
wait_for_file "$TMP/releasing" "$window"
equals signal 2 "$(head -n 1 "$TMP/clock.state")"
touch "$TMP/continue-release"
rc=0
wait "$window" || rc=$?
equals signal 143 "$rc"
test ! -e "$TMP/clock.state"
test ! -e "$TMP/next"
equals signal $'hold count=1 governor=performance\nhold count=2 governor=performance\nrelease count=1 governor=performance\nrelease restored=powersave' "$(cat "$TMP/trace")"
equals signal powersave "$(cat "$TMP/cpu/cpufreq/policy0/scaling_governor")"
status_of signal ended

printf '%s\n' "$quiet" "$loaded" "$capped" "$between"
echo "run-window.test: ok"
