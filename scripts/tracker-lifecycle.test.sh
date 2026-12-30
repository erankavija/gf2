#!/bin/sh
# Tests tracker mounting and locked snapshots in scratch repositories.
# Usage: sh scripts/tracker-lifecycle.test.sh; exits 0 on success, 1 on failure.
# Isolates inherited git and tracker settings; caller repositories stay untouched.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/tracker-lifecycle-test.XXXXXX")
trap 'rm -rf "$TMP"' 0
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
expect() { [ "$2" = "$3" ] || fail "$1: got [$2], expected [$3]"; }

unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_CEILING_DIRECTORIES \
  GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export JIT_DATA_DIR="$TMP/unrelated-data" JIT_WORKTREE_ROOT="$TMP/unrelated-root"
export JIT_AGENT_ID=agent:outer
TEST_GIT=$(command -v git)
REAL_JIT=$(command -v jit) || REAL_JIT=
TEST_LOCK="$TMP/lock-held"
TEST_CALLS="$TMP/jit-calls"
export TEST_GIT TEST_LOCK TEST_CALLS
mkdir -p "$TMP/bin" "$TMP/sp ace'q"
BASE=$(cd "$TMP/sp ace'q" && pwd -P)

cat >"$TMP/bin/jit" <<'SH'
#!/bin/sh
set -eu
[ "$JIT_DATA_DIR" = "$TEST_PRIMARY/.jit" ] || exit 90
[ "$JIT_WORKTREE_ROOT" = "$TEST_CODE" ] || exit 91
[ "${JIT_AGENT_ID-}" = "${TEST_AGENT-agent:outer}" ] || exit 92
case $* in
  validate)
    [ "$(pwd -P)" = "$TEST_CODE" ] || exit 93
    printf 'validate\n' >>"$TEST_CALLS"
    if [ "${TEST_VALIDATE_FAIL:-0}" = 1 ]; then
      echo 'synthetic invalid tracker' >&2
      exit 23
    fi
    ;;
  'worktree exec -- '*)
    printf 'lock\n' >>"$TEST_CALLS"
    [ "${TEST_REFUSE_LOCK:-0}" = 0 ] || exit 24
    shift 3
    : >"$TEST_LOCK"
    trap 'rm -f "$TEST_LOCK"' 0
    rc=0
    "$@" || rc=$?
    exit "$rc"
    ;;
  *) echo "unexpected jit invocation: $*" >&2; exit 94 ;;
esac
SH
cat >"$TMP/bin/git" <<'SH'
#!/bin/sh
set -eu
if [ "${TEST_CHECK_LOCK:-0}" = 1 ]; then
  for arg do
    case $arg in
      add|commit) [ -f "$TEST_LOCK" ] || exit 95 ;;
    esac
  done
fi
exec "$TEST_GIT" "$@"
SH
chmod +x "$TMP/bin/jit" "$TMP/bin/git"
PATH="$TMP/bin:$PATH"
export PATH

init_repo() {
  git init -q --initial-branch=main "$1"
  git -C "$1" config user.name test
  git -C "$1" config user.email test@example.invalid
  git -C "$1" config commit.gpgsign false
}
make_code() {
  init_repo "$1"
  mkdir -p "$1/scripts" "$1/sub/dir"
  cp "$ROOT/scripts/tracker-env" "$1/scripts/"
  cp "$ROOT/scripts/check-references.py" "$1/scripts/"
  for name in tracker-bootstrap tracker-snapshot; do
    if [ -f "$ROOT/scripts/$name" ]; then
      cp "$ROOT/scripts/$name" "$1/scripts/"
    fi
  done
  printf '/.jit/\n' >"$1/.gitignore"
  : >"$1/code"
  git -C "$1" add .
  git -C "$1" commit -qm init
}
bootstrap() { (cd "$TEST_CODE/sub/dir" && "$TEST_CODE/scripts/tracker-bootstrap" "$@"); }
snapshot() { (cd "$TEST_CODE/sub/dir" && TEST_CHECK_LOCK=1 "$TEST_CODE/scripts/tracker-snapshot" "$@"); }
trailer() { git -C "$CODE/.jit" log -1 --format='%(trailers:key=Jit-Agent,valueonly)' | sed '/^$/d'; }
change() { printf '%s\n' "$1" >"$CODE/.jit/record"; }

TRACKER="$BASE/tracker"
init_repo "$TRACKER"
printf '{}\n' >"$TRACKER/index.json"
printf 'old\n' >"$TRACKER/record"
: >"$TRACKER/remove-me"
cat >"$TRACKER/.gitignore" <<'EOF'
# jit:data-root-ignore:begin
/tmp/
# jit:data-root-ignore:end

*.lock
gate-runs/
EOF
git -C "$TRACKER" add .
git -C "$TRACKER" commit -qm init
CODE="$BASE/code"
make_code "$CODE"
TEST_PRIMARY=$CODE TEST_CODE=$CODE
export TEST_PRIMARY TEST_CODE

# A valid mount must run validation through the entry point from the code root.
bootstrap "$TRACKER" >"$TMP/findings" 2>&1 ||
  fail "valid mount: $(cat "$TMP/findings")"
expect 'mounted origin' "$(git -C "$CODE/.jit" remote get-url origin)" "$TRACKER"
expect 'mount validation' "$(cat "$TEST_CALLS")" validate
[ -f "$CODE/.jit/index.json" ] || fail 'mount lost the store index'
rm -rf "$CODE/.jit"
: >"$TEST_CALLS"

rc=0
bootstrap >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'mount without an argument succeeded'
[ ! -e "$CODE/.jit" ] || fail 'mount without an argument created a store'

for form in directory file symlink; do
  case $form in
    directory) mkdir "$CODE/.jit"; : >"$CODE/.jit/keep" ;;
    file) printf 'keep\n' >"$CODE/.jit" ;;
    symlink) ln -s "$TMP/missing" "$CODE/.jit" ;;
  esac
  before=$(git -C "$CODE" status --porcelain --ignored -uall)
  rc=0
  bootstrap "$TRACKER" >"$TMP/findings" 2>&1 || rc=$?
  [ "$rc" -ne 0 ] || fail "mount over existing $form succeeded"
  expect "existing $form unchanged" "$(git -C "$CODE" status --porcelain --ignored -uall)" "$before"
  case $form in
    directory) [ -f "$CODE/.jit/keep" ] || fail 'existing directory changed' ;;
    file) expect 'existing file' "$(cat "$CODE/.jit")" keep ;;
    symlink) expect 'existing symlink' "$(readlink "$CODE/.jit")" "$TMP/missing" ;;
  esac
  rm -rf "$CODE/.jit"
done

# Minimal linked-checkout metadata exercises git discovery without worktree commands.
LINKED="$BASE/linked"
mkdir -p "$LINKED/sub/dir" "$CODE/.git/worktrees/linked"
cp -R "$CODE/scripts" "$LINKED/scripts"
printf 'gitdir: %s/.git/worktrees/linked\n' "$CODE" >"$LINKED/.git"
printf '%s/.git\n' "$LINKED" >"$CODE/.git/worktrees/linked/gitdir"
printf '../..\n' >"$CODE/.git/worktrees/linked/commondir"
printf 'ref: refs/heads/main\n' >"$CODE/.git/worktrees/linked/HEAD"
TEST_CODE=$LINKED
rc=0
bootstrap "$TRACKER" >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'mount in linked checkout succeeded'
[ ! -e "$CODE/.jit" ] && [ ! -e "$LINKED/.jit" ] || fail 'linked mount changed a checkout'
[ ! -s "$TEST_CALLS" ] || fail 'refused mount invoked jit'
TEST_CODE=$CODE

FAILED="$BASE/invalid-mount"
make_code "$FAILED"
TEST_PRIMARY=$FAILED TEST_CODE=$FAILED
rc=0
TEST_VALIDATE_FAIL=1 bootstrap "$TRACKER" >"$TMP/findings" 2>&1 || rc=$?
expect 'validation failure status' "$rc" 23
grep -q 'synthetic invalid tracker' "$TMP/findings" || fail 'validation findings hidden'
[ -f "$FAILED/.jit/index.json" ] || fail 'failed validation removed the mounted store'
git -C "$FAILED/.jit" rev-parse --verify HEAD >/dev/null

TEST_PRIMARY=$CODE TEST_CODE=$CODE
mkdir "$CODE/.jit"
: >"$CODE/.jit/index.json"
head=$(git -C "$CODE" rev-parse HEAD)
before=$(git -C "$CODE" status --porcelain --ignored -uall)
rc=0
snapshot >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'snapshot accepted a store inside the code repository'
expect 'code HEAD after refusal' "$(git -C "$CODE" rev-parse HEAD)" "$head"
expect 'code status after refusal' "$(git -C "$CODE" status --porcelain --ignored -uall)" "$before"
rm -rf "$CODE/.jit"
bootstrap "$TRACKER" >"$TMP/findings" 2>&1 || fail 'remount failed'
git -C "$CODE/.jit" config user.name test
git -C "$CODE/.jit" config user.email test@example.invalid
git -C "$CODE/.jit" config commit.gpgsign false

# HEAD differs from main, so the subject must resolve the named code ref.
main=$(git -C "$CODE" rev-parse --short=12 refs/heads/main)
git -C "$CODE" symbolic-ref HEAD refs/heads/topic
printf 'topic\n' >"$CODE/code"
git -C "$CODE" add code
git -C "$CODE" commit -qm topic

head=$(git -C "$CODE/.jit" rev-parse HEAD)
snapshot >"$TMP/findings" 2>&1 || fail 'clean snapshot failed'
expect 'clean snapshot HEAD' "$(git -C "$CODE/.jit" rev-parse HEAD)" "$head"
expect 'clean snapshot names the head' "$(cat "$TMP/findings")" \
  "tracker-snapshot: nothing to commit; store head $(git -C "$CODE/.jit" rev-parse --short=12 HEAD)"

printf 'new\n' >"$CODE/.jit/record"
: >"$CODE/.jit/added"
rm "$CODE/.jit/remove-me"
mkdir -p "$CODE/.jit/tmp" "$CODE/.jit/gate-runs" "$CODE/.jit/nested"
for local in write.lock nested/write.lock tmp/local gate-runs/local; do
  : >"$CODE/.jit/$local"
done
rc=0
TEST_REFUSE_LOCK=1 snapshot >"$TMP/findings" 2>&1 || rc=$?
expect 'lock refusal status' "$rc" 24
expect 'lock refusal HEAD' "$(git -C "$CODE/.jit" rev-parse HEAD)" "$head"
git -C "$CODE/.jit" diff --cached --quiet || fail 'lock refusal staged changes'

cat >"$CODE/.jit/.git/hooks/pre-commit" <<'SH'
#!/bin/sh
[ -f "$TEST_LOCK" ] || exit 96
[ "${TEST_COMMIT_FAIL:-0}" = 0 ] || exit 25
SH
chmod +x "$CODE/.jit/.git/hooks/pre-commit"
rc=0
TEST_COMMIT_FAIL=1 snapshot >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'commit failure returned success'
expect 'failed commit HEAD' "$(git -C "$CODE/.jit" rev-parse HEAD)" "$head"

# Snapshots run the reference checker in the invoking worktree.
TEST_CODE=$LINKED
start=$(date -u +%Y-%m-%dT%H:%M:%SZ)
TEST_VALIDATE_FAIL=1 snapshot >"$TMP/findings" 2>&1 ||
  fail "changed snapshot: $(cat "$TMP/findings")"
end=$(date -u +%Y-%m-%dT%H:%M:%SZ)
subject=$(git -C "$CODE/.jit" log -1 --format=%s)
printf '%s\n' "$subject" | grep -Eq "^snapshot [0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z main $main$" ||
  fail "snapshot subject: $subject"
stamp=${subject#snapshot }
stamp=${stamp% main *}
expect 'UTC timestamp in invocation interval' \
  "$(printf '%s\n%s\n%s\n' "$start" "$stamp" "$end" | LC_ALL=C sort | sed -n 2p)" "$stamp"
expect 'snapshot parent' "$(git -C "$CODE/.jit" rev-parse HEAD^)" "$head"
expect 'snapshot names its commit' "$(cat "$TMP/findings")" \
  "tracker-snapshot: committed $(git -C "$CODE/.jit" rev-parse --short=12 HEAD)"
expect 'snapshot contents' "$(git -C "$CODE/.jit" ls-tree --name-only HEAD)" \
  "$(printf '.gitignore\nadded\nindex.json\nrecord')"
expect 'snapshot changed contents' "$(git -C "$CODE/.jit" show HEAD:record)" new
git -C "$CODE/.jit" diff --quiet || fail 'snapshot left unstaged changes'
git -C "$CODE/.jit" diff --cached --quiet || fail 'snapshot left staged changes'
head=$(git -C "$CODE/.jit" rev-parse HEAD)
snapshot >"$TMP/findings" 2>&1 || fail 'snapshot with only ignored files failed'
expect 'ignored-only snapshot HEAD' "$(git -C "$CODE/.jit" rev-parse HEAD)" "$head"

# --- The trailer names the agent that took the snapshot ---------------------
TEST_CODE=$CODE
expect 'caller agent trailer' "$(git -C "$CODE/.jit" log -1 --format='%(trailers:key=Jit-Agent,valueonly)' HEAD | sed '/^$/d')" agent:outer
# A linked worktree's identity comes from scripts/tracker-env.
TEST_CODE=$LINKED
change linked
(unset JIT_AGENT_ID; TEST_AGENT=agent:linked snapshot) >"$TMP/findings" 2>&1 ||
  fail "linked identity snapshot: $(cat "$TMP/findings")"
expect 'linked agent trailer' "$(trailer)" agent:linked
TEST_CODE=$CODE
# Without JIT_AGENT_ID the commit carries no trailer.
change unknown
(unset JIT_AGENT_ID; TEST_AGENT= snapshot) >"$TMP/findings" 2>&1 ||
  fail "unknown identity snapshot: $(cat "$TMP/findings")"
expect 'no agent, no trailer' "$(git -C "$CODE/.jit" log -1 --format=%b)" ''
printf '%s\n' "$(git -C "$CODE/.jit" log -1 --format=%s)" | grep -Eq "^snapshot [0-9TZ:-]+ main $main$" ||
  fail "subject with trailer: $(git -C "$CODE/.jit" log -1 --format=%s)"

# --- Push only on request -----------------------------------------------------
rc=0
snapshot --pull >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'unknown argument accepted'
rc=0
snapshot --push extra >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'extra argument accepted'
# Without --push an unreachable origin is never contacted.
git -C "$CODE/.jit" remote set-url origin "$TMP/no-such-remote"
change local-only
snapshot >"$TMP/findings" 2>&1 || fail "snapshot without push: $(cat "$TMP/findings")"
local_head=$(git -C "$CODE/.jit" rev-parse HEAD)
# A failed push names the remote and keeps the commit.
change unpushed
rc=0
snapshot --push >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'failed push returned success'
grep -qF "$TMP/no-such-remote" "$TMP/findings" || fail "push failure message: $(cat "$TMP/findings")"
[ "$(git -C "$CODE/.jit" rev-parse HEAD^)" = "$local_head" ] || fail 'failed push lost the commit'
HOME_REMOTE="$BASE/home.git"
git init -q --bare --initial-branch=main "$HOME_REMOTE"
git -C "$CODE/.jit" remote set-url origin "$HOME_REMOTE"
# A clean store with --push sends the commits left unpushed.
snapshot --push >"$TMP/findings" 2>&1 || fail "clean push: $(cat "$TMP/findings")"
expect 'clean push reaches home' "$(git -C "$HOME_REMOTE" rev-parse main)" "$(git -C "$CODE/.jit" rev-parse HEAD)"
change pushed
snapshot --push >"$TMP/findings" 2>&1 || fail "push: $(cat "$TMP/findings")"
expect 'pushed snapshot reaches home' "$(git -C "$HOME_REMOTE" rev-parse main)" "$(git -C "$CODE/.jit" rev-parse HEAD)"
expect 'pushed snapshot content' "$(git -C "$HOME_REMOTE" show main:record)" pushed
change not-pushed
snapshot >"$TMP/findings" 2>&1 || fail "unpushed snapshot: $(cat "$TMP/findings")"
[ "$(git -C "$HOME_REMOTE" rev-parse main)" != "$(git -C "$CODE/.jit" rev-parse HEAD)" ] ||
  fail 'snapshot without --push pushed'

# Refusal preserves the existing index, including staged edits. Reports cover
# staged and untracked files, including names that Git would quote without -z.
head=$(git -C "$CODE/.jit" rev-parse HEAD)
store_prefix=.jit
missing_doc="docs/snapshot-$head.md"
printf '%s\n' "$missing_doc" >"$CODE/.jit/staged note.md"
git -C "$CODE/.jit" add 'staged note.md'
printf 'see /tmp/snapshot-input\n' >"$CODE/.jit/untracked: note.md"
cp "$CODE/.jit/.git/index" "$TMP/store-index"
rc=0
snapshot >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'snapshot committed staged reference faults'
expect 'reference refusal HEAD' "$(git -C "$CODE/.jit" rev-parse HEAD)" "$head"
cmp -s "$TMP/store-index" "$CODE/.jit/.git/index" || fail 'reference refusal changed the store index'
grep -qxF "$store_prefix/staged note.md:1: $missing_doc" "$TMP/findings" || fail 'staged fault hidden'
grep -qxF "$store_prefix/untracked: note.md:1: host-local path /tmp/snapshot-input" "$TMP/findings" || fail 'untracked fault hidden'
grep -q 'refus.*2' "$TMP/findings" || fail 'reference refusal count hidden'

# Seed a preexisting fault, then leave it unchanged while snapshotting an edit.
printf 'see resolved by the test\n' >"$CODE/.jit/untracked: note.md"
git -C "$CODE/.jit" -c core.hooksPath=/dev/null commit -qm 'seed existing reference fault'
snapshot >"$TMP/findings" 2>&1 || fail "snapshot with unchanged fault: $(cat "$TMP/findings")"
grep -qi 'warning' "$TMP/findings" || fail 'unchanged fault warning hidden'
grep -qxF "$store_prefix/staged note.md:1: $missing_doc" "$TMP/findings" || fail 'unchanged fault hidden'
expect 'snapshot committed the pending file' "$(git -C "$CODE/.jit" show 'HEAD:untracked: note.md')" 'see resolved by the test'

# A checker crash cannot be mistaken for a completed scan with faults.
mkdir "$CODE/.jit/issues"
printf 'malformed\n' >"$CODE/.jit/issues/broken.json"
head=$(git -C "$CODE/.jit" rev-parse HEAD)
cp "$CODE/.jit/.git/index" "$TMP/store-index"
rc=0
snapshot >"$TMP/findings" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || fail 'snapshot ignored a checker crash'
grep -qF 'reference check failed' "$TMP/findings" || fail 'checker crash hidden'
expect 'checker crash HEAD' "$(git -C "$CODE/.jit" rev-parse HEAD)" "$head"
cmp -s "$TMP/store-index" "$CODE/.jit/.git/index" || fail 'checker crash changed the store index'

# The installed jit keeps claims, leases and locks in the store. A claim and a
# gate run leave the code repository's git directory as it was, verdict pins aside.
git_state() {
  find "$1/.git" -type f ! -path '*/refs/jit/pinned/*' -exec cksum {} + | sort
}
if [ -n "$REAL_JIT" ]; then
  unset JIT_DATA_DIR JIT_WORKTREE_ROOT
  ln -sf "$REAL_JIT" "$TMP/bin/jit"
  CONTROL="$BASE/control"
  init_repo "$CONTROL"
  mkdir "$CONTROL/scripts"
  for name in tracker-env pin-verdict-run.py landing_gates.py; do
    cp "$ROOT/scripts/$name" "$CONTROL/scripts/"
  done
  printf '/.jit/\n__pycache__/\n' >"$CONTROL/.gitignore"
  git -C "$CONTROL" add .
  git -C "$CONTROL" commit -qm init
  init_repo "$CONTROL/.jit"
  (cd "$CONTROL" && JIT_DATA_DIR="$CONTROL/.jit" JIT_WORKTREE_ROOT="$CONTROL" jit init >/dev/null)
  cat >>"$CONTROL/.jit/gates.toml" <<'EOF'
[[gates]]
version = 1
key = "ci"
title = "ci"
description = "passes"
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
EOF
  git -C "$CONTROL" worktree add -q -b control-linked "$BASE/control-linked"
  for checkout in "$CONTROL" "$BASE/control-linked"; do
    cd "$checkout"
    issue=$(scripts/tracker-env jit issue create --title control --gate ci --json |
      python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])')
    git_state "$CONTROL" >"$TMP/before"
    scripts/tracker-env jit claim acquire "$issue" >/dev/null
    scripts/tracker-env jit gate evaluate "$issue" ci >/dev/null
    git_state "$CONTROL" >"$TMP/after"
    cmp "$TMP/before" "$TMP/after" ||
      fail "a claim and a gate run from $checkout changed the code repository's git directory"
  done
else
  echo 'tracker control-state test skipped: jit is not on PATH'
fi

echo 'tracker lifecycle self-test passed'
