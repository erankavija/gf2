#!/usr/bin/env bash
# Behavioral test for scripts/test-budgets-gate.sh with a scripted process
# table for every case and a scripted budget run, so no cargo step runs. Every
# handover waits on an event or its producer exiting; cargo-ci bounds the step.
set -euo pipefail

# Every process the test starts inherits GF2_SELFTEST_REAP; on exit the test
# kills each one left, setsid and orphaned ones included.
[[ "${GF2_SELFTEST_REAP:-}" == "$$" ]] || GF2_SELFTEST_REAP=$$ exec bash "${BASH_SOURCE[0]}" "$@"
export GF2_SELFTEST_REAP
reap() {
  python3 -B - "$$" <<'PY'
import os, signal, sys, time
mark = ("GF2_SELFTEST_REAP=" + sys.argv[1]).encode()
spare = {os.getpid(), int(sys.argv[1])}
while True:
    left = []
    for p in filter(str.isdigit, os.listdir("/proc")):
        try:
            with open(f"/proc/{p}/environ", "rb") as f:
                if int(p) not in spare and mark in f.read().split(b"\0"):
                    left.append(int(p))
        except OSError:
            pass
    if not left:
        sys.exit(0)
    for p in left:
        try:
            os.kill(p, signal.SIGKILL)
        except OSError:
            pass
    time.sleep(0.02)
PY
}

ROOT=$(cd "$(dirname "$0")/.." && pwd)
GATE="$ROOT/scripts/test-budgets-gate.sh"
TMP=$(mktemp -d)
cleanup() {
  reap || echo "test-budgets-gate test: processes survived the reap" >&2
  rm -rf "$TMP"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
fail() { echo "FAIL: $*" >&2; exit 1; }

# Shared event waits identify processes by PID and start time, treating zombies
# as exited. Real /proc supplies liveness only, never the gate's load.
export GF2_TEST_WAIT="$TMP/events.py" GF2_TEST_SAMPLER="$TMP/sampler"
export GF2_TEST_BUDGETS_SAMPLER_HOOK="$TMP/sampler-hook"
export GF2_TEST_BUDGETS_CLEANUP_HOOK="$TMP/cleanup-hook"
cat >"$GF2_TEST_WAIT" <<'PY'
from pathlib import Path
import os, select, signal, sys, time

def stat(pid):
    try:
        with open(f'/proc/{pid}/stat') as f:
            fields = f.read().rsplit(')', 1)[1].split()
        return fields[0], fields[19]
    except (FileNotFoundError, ProcessLookupError):
        return None

def gone(pid, before):
    now = stat(pid)
    return now is None or before is None or now[1] != before[1] or now[0] == 'Z'

def until(cond, what, producer=lambda: True):
    while not cond():
        if not producer():
            # The producer may publish the event just before it exits.
            assert cond(), f'{what}: producer exited before the event'
            return
        time.sleep(0.01)

if __name__ == '__main__':
    if len(sys.argv) == 2:
        # A fixture ends even when SIGKILL prevents the shell's EXIT cleanup.
        if os.environ.get('GF2_TEST_IGNORE_TERM') == '1':
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
        if 'GF2_TEST_READY' in os.environ:
            ready = Path(os.environ['GF2_TEST_READY'])
            temporary = ready.with_name(ready.name + '.tmp')
            temporary.write_text(str(os.getpid()))
            temporary.replace(ready)
        pid = int(sys.argv[1])
        before = stat(pid)
        while not gone(pid, before):
            if 'GF2_TEST_SIGNAL_CONTROL' not in os.environ:
                time.sleep(0.01)
                continue
            fd = int(os.environ['GF2_TEST_SIGNAL_CONTROL'])
            if select.select([fd], [], [], 0.01)[0]:
                assert os.read(fd, 1) == b''
                Path(os.environ['GF2_TEST_SURVIVED']).touch()
                break
        sys.exit(0)
    pid, name, expected = sys.argv[1:]
    pid, path = int(pid), Path(name)
    before = stat(pid)
    def observed():
        if not path.exists():
            return False
        text = path.read_text()
        return expected in text
    until(observed, f'waiting for {expected!r} in {path} (producer {pid})',
          lambda: not gone(pid, before))
PY
cat >"$GF2_TEST_BUDGETS_SAMPLER_HOOK" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
echo "$1" >"$GF2_TEST_SAMPLER.tmp"
mv "$GF2_TEST_SAMPLER.tmp" "$GF2_TEST_SAMPLER"
SH
chmod +x "$GF2_TEST_BUDGETS_SAMPLER_HOOK"
cat >"$GF2_TEST_BUDGETS_CLEANUP_HOOK" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[[ -z "${GF2_TEST_CLEANUP:-}" ]] || : >"$GF2_TEST_CLEANUP"
SH
chmod +x "$GF2_TEST_BUDGETS_CLEANUP_HOOK"
# Import without creating bytecode in the fixture directory.
export PYTHONPATH="$TMP${PYTHONPATH:+:$PYTHONPATH}" PYTHONDONTWRITEBYTECODE=1

export GF2_QUIET_SAMPLE=0.05 GF2_QUIET_POLL=0.1 GF2_QUIET_LOAD=4
export GF2_TEST_BUDGETS_GRACE=0.1
new_proc() { export GF2_PROC="$TMP/proc-$1"; mkdir "$GF2_PROC"; }
# `load PID N [MARKER [STATE]]` creates N threads, with or without a run marker.
# The environ file is complete before any thread exists. `unload PID` removes
# the fake process.
load() {
  local i
  mkdir -p "$GF2_PROC/$1/task"
  if [[ -n "${3:-}" ]]; then
    printf 'GF2_TEST_BUDGETS_RUN=%s\0' "$3" >"$GF2_PROC/$1/environ"
  else
    printf 'HOME=/\0' >"$GF2_PROC/$1/environ"
  fi
  for ((i = 0; i < $2; i++)); do
    mkdir -p "$GF2_PROC/$1/task/$i"
    echo "$i (spin) ${4:-R} 1 1 1" >"$GF2_PROC/$1/task/$i/stat"
  done
}
unload() { rm -rf "${GF2_PROC:?}/$1"; }
export -f load unload
wait_for() { python3 "$GF2_TEST_WAIT" "$@"; }
# Only the controller keeps the pipe's write end; its death delivers EOF to the
# budget. Passing the read FD explicitly avoids bash's background /dev/null stdin.
sampled_gate() {
  python3 - "$GATE" "$@" <<'PYSAMPLE'
from pathlib import Path
import os, subprocess, sys
from events import stat, gone, until
ready, out, err, mode = sys.argv[2:]
r, w = os.pipe()
# A dead budget can leave the gate waiting on its fake outside load.
producer = Path(ready + '.producer')
env = dict(os.environ, GF2_TEST_CONTROL=str(r), GF2_TEST_PRODUCER=str(producer))
env['GF2_TEST_BUDGETS_CMD'] = (
    'echo "$$" >"$GF2_TEST_PRODUCER.tmp" && '
    'mv "$GF2_TEST_PRODUCER.tmp" "$GF2_TEST_PRODUCER" || exit 3; '
    + env['GF2_TEST_BUDGETS_CMD'])
with open(out, 'w') as stdout, open(err, 'w') as stderr:
    p = subprocess.Popen([sys.argv[1]], env=env, pass_fds=(r,), stdout=stdout, stderr=stderr)
os.close(r)
try:
    until(producer.exists, 'the budget did not publish its PID', lambda: p.poll() is None)
    budget = int(producer.read_text())
    budget_before = stat(budget)
    def budget_alive():
        return p.poll() is None and not gone(budget, budget_before)
    until(lambda: Path(ready).exists(), 'the budget did not become ready', budget_alive)
    sampler = int(Path(os.environ['GF2_TEST_SAMPLER']).read_text())
    before = stat(sampler)
    samples = Path(os.environ['GF2_TEST_BUDGETS_SAMPLES'])
    target = len(samples.read_text().splitlines()) + 2
    def observed():
        lines = samples.read_text().splitlines()
        if mode == 'own':
            assert all(int(n) == 0 for n in lines), "the sampler counted the run's own load"
        if len(lines) < target:
            return False
        assert mode != 'busy' or any(int(n) > 0 for n in lines), 'the sampler missed the outside load'
        return True
    until(observed, 'the sampler did not observe the fixture',
          lambda: budget_alive() and not gone(sampler, before))
    os.write(w, b'\n')
    assert p.wait() == 0, f'the sampled gate exited {p.returncode}: {Path(err).read_text()}'
finally:
    os.close(w)
    p.kill()
    p.wait()
PYSAMPLE
}

# --- 1. A quiet host runs the budget once and passes or fails with it -------
new_proc quiet-pass
load 9000 8 '' S
rm "$GF2_PROC/9000/environ"
GF2_TEST_BUDGETS_CMD="echo run >>'$TMP/runs1'" "$GATE" >/dev/null || fail "passing budget run failed the gate"
[[ $(wc -l <"$TMP/runs1") == 1 ]] || fail "quiet passing run repeated"
new_proc quiet-fail
rc=0
GF2_TEST_BUDGETS_CMD="echo run >>'$TMP/runs2'; exit 1" "$GATE" >/dev/null 2>"$TMP/err2" || rc=$?
[[ "$rc" == 1 ]] || fail "a budget failure on a quiet host did not fail the gate (exit $rc)"
[[ $(wc -l <"$TMP/runs2") == 1 ]] || fail "quiet failing run repeated"
grep -qF "failed on a quiet host" "$TMP/err2" || fail "quiet failure not reported: $(cat "$TMP/err2")"

# --- 2. An outside load source makes the gate wait, then run ----------------
new_proc outside
load 9100 3
load 9101 3 another-run D
GF2_TEST_BUDGETS_CMD="echo run >>'$TMP/runs3'" "$GATE" >/dev/null 2>"$TMP/err3" &
pid=$!
wait_for "$pid" "$TMP/err3" 'waiting for a quiet host: 6 runnable threads'
[[ ! -e "$TMP/runs3" ]] || fail "the gate ran while the host was busy"
unload 9100
unload 9101
wait "$pid" || fail "the gate failed after waiting"
grep -qF "waiting for a quiet host: 6 runnable threads outside the gate above 4" "$TMP/err3" ||
  fail "the waiting gate did not report the load: $(cat "$TMP/err3")"
[[ $(wc -l <"$TMP/runs3") == 1 ]] || fail "the gate ran while the host was busy"

# --- 3. The run's own load, children included, keeps the host quiet ---------
# The run ends two samples after its load exists, so the sampler scans it; the
# fixtures stay for the final scan.
new_proc own
export GF2_TEST_BUDGETS_SAMPLES="$TMP/samples4"
: >"$GF2_TEST_BUDGETS_SAMPLES"
cmd="echo run >>'$TMP/runs4'; load \$\$ 8 \"\$GF2_TEST_BUDGETS_RUN\"; bash -c 'load \$\$ 8 \"\$GF2_TEST_BUDGETS_RUN\" D' & wait
: >'$TMP/ready4.tmp'; mv '$TMP/ready4.tmp' '$TMP/ready4'
IFS= read -r response <&\"\$GF2_TEST_CONTROL\""
GF2_TEST_BUDGETS_CMD="$cmd" sampled_gate "$TMP/ready4" "$TMP/out4" "$TMP/err4" own || fail "a self-loading run failed: $(cat "$TMP/err4")"
[[ $(wc -l <"$TMP/runs4") == 1 ]] || fail "the gate counted its own load as busy: $(cat "$TMP/err4")"
! grep -qv '^0$' "$GF2_TEST_BUDGETS_SAMPLES" || fail "the sampler counted the run's own load: $(cat "$GF2_TEST_BUDGETS_SAMPLES")"
grep -qF "passed on a quiet host" "$TMP/out4" || fail "self-loading run not reported as passing"

# --- 4. Outside load during a run repeats it, even a failing or quiet-ending one
# The first run removes its outside load once a sample has counted it, so only
# the sampler sees it; the final scan sees a quiet table.
new_proc during
export GF2_TEST_BUDGETS_SAMPLES="$TMP/samples5"
: >"$GF2_TEST_BUDGETS_SAMPLES"
cmd="n=\$(cat '$TMP/n' 2>/dev/null || echo 0); echo \$((n + 1)) >'$TMP/n'
if [[ \$n == 0 ]]; then
  load 9300 1
  : >'$TMP/ready5.tmp'; mv '$TMP/ready5.tmp' '$TMP/ready5'
  IFS= read -r response <&\"\$GF2_TEST_CONTROL\" || exit 3
  unload 9300
  exit 1
fi"
# A single active thread must exceed the bound in this case.
GF2_QUIET_LOAD=0 GF2_TEST_BUDGETS_CMD="$cmd" sampled_gate "$TMP/ready5" "$TMP/out5" "$TMP/err5" busy || fail "a busy-host failure failed the gate: $(cat "$TMP/err5")"
[[ $(cat "$TMP/n") == 2 ]] || fail "the busy run ran $(cat "$TMP/n") times, expected a repeat"
grep -qF "became busy during the run" "$TMP/err5" || fail "the repeat was not reported: $(cat "$TMP/err5")"
[[ $(grep -c 'passed on a quiet host' "$TMP/out5") == 1 ]] || fail "contended run claimed success"
unset GF2_TEST_BUDGETS_SAMPLES

# --- 5. The default bound is relative to the core count ---------------------
new_proc default
cores=$(getconf _NPROCESSORS_ONLN)
load 9400 "$(awk -v c="$cores" 'BEGIN { print int(c * 0.25) + 1 }')"
GF2_QUIET_LOAD='' GF2_TEST_BUDGETS_CMD=true "$GATE" >/dev/null 2>"$TMP/err6" &
pid=$!
wait_for "$pid" "$TMP/err6" 'waiting for a quiet host:'
unload 9400
wait "$pid" || fail "default-bound gate failed"
grep -qF "($cores cores)" "$TMP/err6" || fail "load above a quarter of the cores did not wait: $(cat "$TMP/err6")"

# --- 6. An unreadable process table fails the gate instead of waiting -------
rc=0
GF2_PROC="$TMP/absent" GF2_TEST_BUDGETS_CMD=true "$GATE" >/dev/null 2>"$TMP/err7" || rc=$?
[[ "$rc" == 2 ]] || fail "an unreadable process table exited $rc, expected 2"

# --- 7. Signals stop the run, including a child that ignores TERM -----------
# The Python drivers stop the gate and every process they watched on any exit.
for signal in TERM INT; do
  for phase in waiting running stubborn; do
    new_proc "signal-$signal-$phase"
    export GF2_TEST_IGNORE_TERM=0
    [[ "$phase" != stubborn ]] || export GF2_TEST_IGNORE_TERM=1
    if [[ "$phase" == waiting ]]; then load 9500 6; else unload 9500; fi
    export GF2_TEST_READY="$TMP/ready-$signal-$phase"
    # Only the fixture marks the child, proving cleanup uses the fake table.
    # shellcheck disable=SC2016 # expanded by the budget shell and its child
    GF2_TEST_BUDGETS_CMD='load "$$" 1 "$GF2_TEST_BUDGETS_RUN" S; env -u GF2_TEST_BUDGETS_RUN bash -c '\''load "$$" 1 "$1" S; exec python3 "$GF2_TEST_WAIT" "$GF2_SELFTEST_REAP"'\'' _ "$GF2_TEST_BUDGETS_RUN" & wait' python3 - "$GATE" "$signal" "$phase" "$TMP/err-$signal-$phase" <<'PYTEST'
import os, signal, subprocess, sys
from pathlib import Path
sig = getattr(signal, 'SIG' + sys.argv[2])
phase, err = sys.argv[3], sys.argv[4]
from events import stat, gone, until
def descendants(pid):
    try:
        children = open(f'/proc/{pid}/task/{pid}/children').read().split()
    except (FileNotFoundError, ProcessLookupError):
        return []
    return [int(c) for c in children] + [d for c in children for d in descendants(int(c))]
# EOF releases a surviving fixture only after cleanup has sent its signals.
# This exposes a missing kill without leaving the gate blocked in wait.
r, w = os.pipe()
cleanup, survived = Path(err + '.cleanup'), Path(err + '.survived')
env = dict(os.environ, GF2_TEST_SIGNAL_CONTROL=str(r),
           GF2_TEST_CLEANUP=str(cleanup), GF2_TEST_SURVIVED=str(survived))
# Bash cannot trap SIGINT if an asynchronous ancestor ignored it.
p = subprocess.Popen([sys.argv[1]], env=env, pass_fds=(r,), stderr=open(err, 'w'),
                     preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL))
os.close(r)
watched = []
try:
    if phase == 'waiting':
        until(lambda: 'waiting for a quiet host:' in open(err).read(), 'the gate did not wait', lambda: p.poll() is None)
    else:
        until(lambda: os.path.exists(os.environ['GF2_TEST_READY']), 'the budget child did not start', lambda: p.poll() is None)
    until(lambda: descendants(p.pid), 'the gate has no process to watch', lambda: p.poll() is None)
    watched = [(c, s) for c in descendants(p.pid) if (s := stat(c))]
    if phase != 'waiting':
        child = int(open(os.environ['GF2_TEST_READY']).read())
        assert child in [c for c, _ in watched], 'the budget child is not watched'
    p.send_signal(sig)
    if phase != 'waiting':
        until(cleanup.exists, 'the gate did not reach cleanup', lambda: p.poll() is None)
        os.close(w)
        w = None
    assert p.wait() == 128 + sig, f'a signal exited {p.returncode}'
    assert not survived.exists(), 'a budget child survived cleanup without TERM'
    until(lambda: all(gone(c, s) for c, s in watched), 'a child survived the signal')
finally:
    if w is not None:
        os.close(w)
    p.kill()
    p.wait()
    for c, s in watched:
        if not gone(c, s):
            try:
                os.kill(c, signal.SIGKILL)
            except ProcessLookupError:
                pass
PYTEST
  done
done
unset GF2_TEST_IGNORE_TERM
new_proc group-kill
export GF2_TEST_READY="$TMP/ready-group"
# shellcheck disable=SC2016 # expanded by the budget shell
GF2_TEST_BUDGETS_CMD='load "$$" 1 "$GF2_TEST_BUDGETS_RUN" S; echo "$$" >"$GF2_TEST_READY.tmp"; mv "$GF2_TEST_READY.tmp" "$GF2_TEST_READY"; exec python3 "$GF2_TEST_WAIT" "$GF2_SELFTEST_REAP"' python3 - "$GATE" <<'PYTEST'
import os, signal, subprocess, sys
from events import stat, until
# A forced group kill also reaches the budget shell.
p = subprocess.Popen([sys.argv[1]], process_group=0)
try:
    until(lambda: os.path.exists(os.environ['GF2_TEST_READY']), 'the budget run did not start', lambda: p.poll() is None)
    budget = int(open(os.environ['GF2_TEST_READY']).read())
    before = stat(budget)
    assert os.getpgid(budget) == p.pid, 'the budget run is outside the gate process group'
    os.killpg(p.pid, signal.SIGKILL)
    p.wait()
    until(lambda: (now := stat(budget)) is None or now[1] != before[1] or now[0] == 'Z',
          'the budget run survived the group kill')
finally:
    try:
        os.killpg(p.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    p.wait()
PYTEST

echo "test-budgets-gate: all checks passed"
