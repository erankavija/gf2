#!/bin/sh
# Tests that the landed gate holds a code-producing issue's dependents until
# its code is on main, with the real jit over a scratch code repository whose
# one store two leads share: lead one in a linked worktree without a store,
# lead two in the primary checkout, both through scripts/tracker-env. A
# trivial executed-command gate stands in for cargo-ci. The stand-in jit
# replies of scripts/landing_gates_fixture.py are checked against this jit.
# Usage: sh scripts/check-landed.test.sh; exits 0 on success or, printing the
# reason, when jit is not on PATH; 1 on failure.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
PYTHONPATH="$ROOT/scripts" python3 -B -c '
from landing_gates import GitError, require_git_version
try:
    require_git_version()
except GitError as err:
    raise SystemExit(f"check-landed integration test: {err}")
'

if ! command -v jit >/dev/null 2>&1; then
  echo 'check-landed integration test skipped: jit is not on PATH'
  exit 0
fi

TMP=$(mktemp -d "${TMPDIR:-/tmp}/check-landed-test.XXXXXX")
trap 'rm -rf "$TMP"' 0
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
expect() { [ "$2" = "$3" ] || fail "$1: got [$2], expected [$3]"; }

unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_CEILING_DIRECTORIES \
  GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS
# A gate checker inherits jit's JIT_* settings; the scratch leads set their own.
for name in $(env | sed -n 's/^\(JIT_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$name"; done
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.invalid
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.invalid

BASE=$(cd "$TMP" && pwd -P)
CODE="$BASE/code"
ONE="$BASE/lead-one"
git init -q --initial-branch=main "$CODE"
mkdir "$CODE/scripts"
for name in check-landing check-landed landing_gates.py pin-verdict-run.py sweep-verdict-pins tracker-env; do
  cp "$ROOT/scripts/$name" "$CODE/scripts/"
done
printf '/.jit/\n__pycache__/\n' >"$CODE/.gitignore"
: >"$CODE/code"
git -C "$CODE" add .
git -C "$CODE" commit -qm init
(cd "$CODE" && jit init >/dev/null)
git -C "$CODE" worktree add -q -b topic "$ONE"
[ ! -e "$ONE/.jit" ] || fail 'the linked worktree holds a store'

one() { (cd "$ONE" && scripts/tracker-env jit "$@"); }
two() { (cd "$CODE" && JIT_AGENT_ID=agent:lead-two scripts/tracker-env jit "$@"); }
new_issue() {
  two issue create "$@" --json | python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])'
}
state() {
  two issue show "$1" --json | python3 -c 'import json, sys; print(json.load(sys.stdin)["state"])'
}
available() {
  two query available --json |
    python3 -c 'import json, sys; print(" ".join(i["id"] for i in json.load(sys.stdin)["issues"]))'
}
is_available() {
  case " $(available) " in *" $1 "*) return 0 ;; esac
  return 1
}
# The stand-in replies of scripts/landing_gates_fixture.py against this jit:
# $1 issue, $2 gate, $3 `pending` before a run or `run` after one.
contract() {
  latest=$(two gate status "$1" "$2" --json)
  history=$(two gate status "$1" --all --gate "$2" --json)
  PYTHONPATH="$ROOT/scripts" python3 -B -c '
import json, sys
from landing_gates_fixture import envelope, executed, not_run
latest, history, form = json.loads(sys.argv[1]), json.loads(sys.argv[2]), sys.argv[3]
expect = envelope([not_run(sys.argv[4])] if form == "pending" else [executed("ci", "0" * 40, 1)])
problems = []
if sorted(latest) != sorted(expect) or latest["count"] != 1 or len(latest["results"]) != 1:
    problems.append(f"latest envelope {sorted(latest)} count {latest.get("count")}")
entry = latest["results"][0]
if form == "pending" and entry != expect["results"][0]:
    problems.append(f"entry without a run {entry}")
if form == "run":
    if sorted(entry) != sorted(expect["results"][0]):
        problems.append(f"run fields {sorted(entry)}, fixture {sorted(expect["results"][0])}")
    if not history["results"] or history["results"][0]["run_id"] != entry["run_id"]:
        problems.append("history does not list the latest run first")
if sorted(history) != sorted(expect) or history["count"] != len(history["results"]):
    problems.append(f"history envelope {sorted(history)}")
print("; ".join(problems) or "ok")
' "$latest" "$history" "$3" "$2"
}

run_commit() {
  two gate status "$1" "$2" --json |
    python3 -c 'import json, sys; [run] = json.load(sys.stdin)["results"]; print(run.get("commit"))'
}

cat >"$CODE/.jit/gates.toml" <<'EOF'
[[gates]]
version = 1
key = "ci"
title = "ci"
description = "stand-in for cargo-ci"
stage = "postcheck"
mode = "auto"
priority = 100

[gates.checker]
type = "exec"
command = "true"
timeout_seconds = 300
pass_context = false
env = {}

[gates.reserved]

[gates.inputs]
roots = ["code"]

[[gates]]
version = 1
key = "rev"
title = "review"
description = "stand-in for code review"
stage = "postcheck"
mode = "auto"
priority = 100

[gates.checker]
type = "exec"
command = "true"
timeout_seconds = 300
pass_context = false
env = {}

[gates.reserved]
counts_by = "issue-commits"

[[gates]]
version = 1
key = "landed"
title = "landed"
description = "code is on main"
stage = "postcheck"
mode = "auto"
priority = 100

[gates.checker]
type = "exec"
command = "scripts/check-landed"
timeout_seconds = 300
pass_context = false
env = {}

[gates.reserved]

[[gates]]
version = 1
key = "val"
title = "val"
description = "built-in issue validation"
stage = "postcheck"
mode = "auto"
priority = 100

[gates.checker]
type = "issue_validation"

[gates.reserved]
EOF

# Lead one lands issue $1; lead two watches its dependent. $2 lists the gates
# the issue requires beside ci and landed, passed before ci.
land() {
  extra=
  for gate in $2; do extra="$extra --gate $gate"; done
  issue=$(new_issue "code-producing $1" --gate ci --gate landed $extra)
  dependent=$(new_issue "dependent $1")
  two dep add "$dependent" "$issue" -q >/dev/null
  one issue claim "$issue" agent:lead-one -q
  short=$(printf '%.8s' "$issue")
  git -C "$ONE" rebase -q main
  printf '%s\n' "$1" >>"$ONE/code"
  git -C "$ONE" commit -qam "fix(jit:$short): change $1"
  tip=$(git -C "$ONE" rev-parse HEAD)

  expect "$1: ci reply before a run" "$(contract "$issue" ci pending)" ok
  for gate in $2; do
    one gate evaluate "$issue" "$gate" -q || fail "$1: gate $gate failed"
  done
  one gate evaluate "$issue" ci -q || fail "$1: ci failed"
  expect "$1: ci reply after a run" "$(contract "$issue" ci run)" ok
  expect "$1: ci commit" "$(run_commit "$issue" ci)" "$tip"
  one issue update "$issue" --state done -q >/dev/null 2>&1 || :
  expect "$1: state after the last ordinary gate" "$(state "$issue")" gated
  ! is_available "$dependent" || fail "$1: dependent available before the merge"

  rc=0
  one gate evaluate "$issue" landed -q >/dev/null 2>&1 || rc=$?
  expect "$1: landed before the merge" "$rc" 4
  expect "$1: state after a refused landing" "$(state "$issue")" gated
  ! is_available "$dependent" || fail "$1: dependent available after a refused landing"

  printf '%s\n' "$1" >>"$CODE/unrelated"
  git -C "$CODE" add unrelated
  git -C "$CODE" commit -qm "fix(jit:none): advance main"
  git -C "$ONE" rebase -q main
  rebased=$(git -C "$ONE" rev-parse HEAD)
  [ "$rebased" != "$tip" ] || fail "$1: rebase did not rewrite the tip"
  pin="refs/jit/pinned/$short/$tip"
  expect "$1: recorded tip pinned" "$(git -C "$CODE" rev-parse "$pin")" "$tip"
  (cd "$ONE" && scripts/tracker-env scripts/check-landing "$issue" HEAD)
  git -C "$CODE" merge -q --no-ff -m "chore(jit:$short): merge $1" topic
  git -C "$CODE" diff --exit-code "$rebased" HEAD
  expect "$1: merge second parent" "$(git -C "$CODE" rev-parse HEAD^2)" "$rebased"
  ! is_available "$dependent" || fail "$1: dependent available before the landed pass"
  one gate evaluate "$issue" landed -q || fail "$1: landed failed after the merge"
  expect "$1: state after the landed pass" "$(state "$issue")" gated
  one issue update "$issue" --state done -q >/dev/null
  expect "$1: state after landing" "$(state "$issue")" done
  (cd "$ONE" && scripts/tracker-env scripts/sweep-verdict-pins)
  expect "$1: terminal pins swept" "$(git -C "$CODE" for-each-ref "refs/jit/pinned/$short")" ''
  is_available "$dependent" || fail "$1: dependent unavailable after landing"
}

land ci-only ''
# A gate the issue does not require is listed as pending, without a run.
expect 'unrequired gate reply' "$(contract "$issue" val pending)" ok
missing=$(two gate status 00000000-0000-4000-8000-000000000000 ci --json || :)
expect 'missing issue reply' \
  "$(printf '%s' "$missing" | python3 -c 'import json, sys; print(json.load(sys.stdin)["error"]["code"])')" \
  ISSUE_NOT_FOUND
land review-and-built-in 'rev val'

# Use the mounted CI inputs with a one-reference checker in the scratch
# repository. Both jit evaluation and check-landing read this projection.
ci_inputs() {
  (cd "$ROOT" && PYTHONPATH=scripts scripts/tracker-env python3 -B -c '
from landing_gates import gate_definition, parse_gate_key
from landing_gates_fixture import DEFINITIONS, gates_toml
ci = DEFINITIONS["ci"]
for key in ("cargo-ci", "cargo-ci-all"):
    inputs = gate_definition(parse_gate_key(key))["inputs"]
    checker = dict(ci["checker"], command="sh check-index")
    print(gates_toml({key: dict(ci, key=key, inputs=inputs, checker=checker)}))
') >>"$CODE/.jit/gates.toml"

  window=dev/scripts/bench-window
  source=crates/gf2-core/src/lib.rs
  mkdir -p "$CODE/$window" "$CODE/$(dirname "$source")"
  echo 'test -f "$(cat dev/index.md)"' >"$CODE/check-index"
  : >"$CODE/$window/run-window.sh"
  : >"$CODE/$window/queue.tsv"
  : >"$CODE/$source"
  for gate in cargo-ci cargo-ci-all; do
    echo "$window/run-window.sh" >"$CODE/dev/index.md"
    git -C "$CODE" add check-index dev crates
    git -C "$CODE" commit -qm 'valid index'
    issue=$(new_issue "$gate inputs" --gate "$gate" --gate landed)
    two issue claim "$issue" agent:lead-two -q
    two gate evaluate "$issue" "$gate" -q

    echo "$window/missing" >"$CODE/dev/index.md"
    ci_change 'broken reference' executed dev/index.md 4
    echo scripts/check-landing >"$CODE/dev/index.md"
    ci_change 'repaired reference' executed dev/index.md
    queue_changes
  done
}

queue_changes() {
  echo row >>"$CODE/$window/queue.tsv"
  ci_change 'queue append' reused
  : >"$CODE/$window/queue.tsv"
  ci_change 'queue removal' reused
  echo change >>"$CODE/$window/run-window.sh"
  if [ "$gate" = cargo-ci ]; then
    ci_change 'runner edit' reused
  else
    ci_change 'runner edit' executed "$window/run-window.sh"
  fi
  echo change >>"$CODE/$source"
  ci_change 'source edit' executed "$source"
}

# Check the previous verdict before evaluating the new tree. A failed
# verdict also refuses landing, so require the differing path on repair.
ci_change() {
  git -C "$CODE" commit -qam "$1"
  rc=0
  result=$(cd "$CODE" && scripts/tracker-env scripts/check-landing "$issue" HEAD 2>&1) || rc=$?
  if [ "$2" = reused ]; then
    expect "$gate $1 landing ($result)" "$rc" 0
  else
    expect "$gate $1 landing ($result)" "$rc" 1
    case "$result" in
      *"differing input paths: $3"*) ;;
      *) fail "$gate $1 landing: $result" ;;
    esac
  fi
  rc=0
  two gate evaluate "$issue" "$gate" -q >/dev/null 2>&1 || rc=$?
  expect "$gate $1 evaluation" "$rc" "${4:-0}"
  origin=$(two gate status "$issue" "$gate" --json |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["results"][0]["origin"]["derivation"])')
  expect "$gate $1 origin" "$origin" "$2"
}

common=$(git -C "$ROOT" rev-parse --path-format=absolute --git-common-dir)
if [ -f "$(dirname "$common")/.jit/index.json" ]; then
  ci_inputs
else
  echo 'CI input cases skipped: no tracker mounted'
fi

echo 'check-landed integration test passed'
