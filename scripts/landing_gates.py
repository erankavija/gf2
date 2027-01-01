"""Gate reading shared by scripts/check-landing and scripts/check-landed.

Runs `jit ... --json` from PATH with the caller's environment, reads gate
definitions from the store's `gates.toml`, classifies a definition by how its
verdict is reached, follows a reused verdict to the run that executed the
checker, and holds the counting rule of the landing flow in `dev/index.md`
(`verdict_counts`), which both scripts apply. The store is `JIT_DATA_DIR`
when set, otherwise `.jit` under the checkout's top level. Both scripts also
judge the committed Lean extraction over the landing's range
(`judge_extraction`).
"""

import json
import os
import re
import subprocess
import tomllib
from dataclasses import dataclass
from enum import Enum


class JitUnavailable(Exception):
    pass


class JitError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


class GitError(Exception):
    pass


MAIN = "refs/heads/main"
PIN_ROOT = "refs/jit/pinned"


class GateKind(Enum):
    EXECUTED = "executed"
    MANUAL = "manual"
    BUILTIN = "builtin"


class GateMode(Enum):
    AUTO = "auto"
    MANUAL = "manual"


class CheckerType(Enum):
    EXEC = "exec"
    ISSUE_VALIDATION = "issue_validation"
    LABEL_TARGET_VALIDATION = "label_target_validation"
    REPOSITORY_VALIDATION = "repository_validation"


class RunStatus(Enum):
    PASSED = "passed"
    FAILED = "failed"
    ERROR = "error"
    PENDING = "pending"


class RunDerivation(Enum):
    EXECUTED = "executed"
    REUSED = "reused"
    ATTESTED = "attested"


class GateKeyKind(Enum):
    REQUIRED = "required"
    LANDED = "landed"


@dataclass(frozen=True)
class GateKey:
    value: str
    kind: GateKeyKind


class GateLabel(Enum):
    COUNTS = "counts"
    REFUSED = "refused"
    ATTESTED = "attested"
    STORE_JUDGED = "store-judged"
    JUDGED_AFTER_MERGE = "judged after the merge"
    ON_MAIN = "on main"
    NOT_LANDED = "not landed"


class ExtractionLabel(Enum):
    """The landing checkers' verdict on the committed Lean extraction."""

    UNCHANGED = "inputs unchanged"
    REUSED = "reused"
    FRESH = "fresh"
    FAILED = "failed"
    NOT_JUDGED = "not judged"
    ABSENT = "no extraction"


def _parse(enum_type, value, vocabulary):
    try:
        return enum_type(value)
    except (TypeError, ValueError) as error:
        raise JitError(None, f"jit returned unknown {vocabulary} {value!r}") from error


def parse_gate_mode(value):
    """Parses the optional mode from a jit gate definition."""
    return None if value is None else _parse(GateMode, value, "gate mode")


def parse_checker_type(value):
    """Parses the optional checker type from a jit gate definition."""
    return None if value is None else _parse(CheckerType, value, "checker type")


def parse_run_status(value):
    """Parses `passed`, `failed`, `error` or `pending`, preserving an absent status."""
    return None if value is None else _parse(RunStatus, value, "gate run status")


def parse_run_derivation(value):
    """Parses a run origin derivation when one is present."""
    return None if value is None else _parse(RunDerivation, value, "run derivation")


def parse_gate_key(value):
    """Parses a registry key and identifies the special post-merge gate."""
    if not isinstance(value, str):
        raise JitError(None, f"jit returned invalid gate key {value!r}")
    kind = GateKeyKind.LANDED if value == GateKeyKind.LANDED.value else GateKeyKind.REQUIRED
    return GateKey(value, kind)


@dataclass(frozen=True)
class GateEntry:
    """One entry of a `jit gate status` reply.

    `fields` is a run record when `recorded`; otherwise it holds only `key`,
    `status` and, when the gate's state names a run whose record is absent
    from this machine, `run_id`.
    """

    fields: dict
    recorded: bool


def parse_gate_run(reply, run_id=None):
    """Returns one entry of a `jit gate status ... --json` reply as a GateEntry.

    The reply is the envelope `{count, message, results}`. Without `run_id`
    it is the latest view of one gate, whose single entry is the one the
    gate's state names; a latest view that lists no entry is an error, since
    jit lists one for every gate, required or not. With `run_id` it is a
    history view, newest first, and the result is the entry with that id,
    or None. An entry is a run record when it carries `origin`. Run statuses
    (`passed`, `failed`, `error`, `pending`) and derivations are validated.
    """
    results = reply.get("results")
    if not isinstance(results, list) or not all(isinstance(r, dict) for r in results):
        raise JitError(None, "jit gate status printed no results list")
    if reply.get("count") != len(results):
        raise JitError(
            None,
            f"jit gate status counted {reply.get('count')!r} of {len(results)} results",
        )
    for entry in results:
        parse_run_status(entry.get("status"))
        parse_run_derivation((entry.get("origin") or {}).get("derivation"))
    if run_id is not None:
        entry = next((r for r in results if r.get("run_id") == run_id), None)
    elif results:
        entry = results[0]
    else:
        raise JitError(None, "jit gate status listed no entry for the gate")
    return None if entry is None else GateEntry(entry, "origin" in entry)


def run(argv, stdin=None, *, as_text=True):
    """Returns (exit status, standard output, standard error)."""
    with subprocess.Popen(
        argv,
        stdin=None if stdin is None else subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=as_text,
    ) as proc:
        out, err = proc.communicate(stdin)
    return proc.returncode, out, err


def jit(*args, executable="jit"):
    try:
        status, out, err = run([executable, *args, "--json"])
    except OSError as error:
        raise JitUnavailable(f"cannot run jit: {error}") from error
    try:
        data = json.loads(out)
    except json.JSONDecodeError:
        data = None
    if status != 0:
        error = data.get("error", {}) if isinstance(data, dict) else {}
        message = error.get("message") or err.strip() or out.strip()
        raise JitError(
            error.get("code"), f"jit {' '.join(args)} exited {status}: {message}"
        )
    if not isinstance(data, dict):
        raise JitError(None, f"jit {' '.join(args)} printed no JSON object")
    return data


def git(*args, stdin=None, as_text=True):
    return run(["git", *args], stdin, as_text=as_text)


def require_git_version():
    """Checks for git merge-tree with an explicit merge base."""
    status, out, _ = git("--version")
    match = re.match(r"git version (\d+)\.(\d+)", out)
    if status != 0 or not match or tuple(map(int, match.groups())) < (2, 40):
        raise GitError("requires git 2.40 or later for git merge-tree --write-tree --merge-base")


def require_store_entry():
    """Refuses a linked worktree whose store `JIT_DATA_DIR` does not name.

    A linked worktree holds no `.jit`; `scripts/tracker-env` points jit and the
    scripts at the primary checkout's store.
    """
    if os.environ.get("JIT_DATA_DIR"):
        return
    status, out, _ = git("rev-parse", "--absolute-git-dir", "--git-common-dir")
    lines = out.split("\n")
    if status == 0 and len(lines) >= 2 and os.path.realpath(lines[0]) != os.path.realpath(lines[1]):
        raise JitUnavailable(
            "a linked worktree has no tracker store; run through scripts/tracker-env,"
            " e.g. scripts/tracker-env scripts/check-landing <issue> <revision>"
        )


def data_root():
    explicit = os.environ.get("JIT_DATA_DIR")
    if explicit:
        return explicit
    status, out, err = git("rev-parse", "--show-toplevel")
    if status != 0:
        raise JitUnavailable(f"cannot locate the store: {err.strip()}")
    return os.path.join(out.strip(), ".jit")


def gate_definition(key):
    """Returns the `[[gates]]` entry of `key` from the store's `gates.toml`."""
    path = os.path.join(data_root(), "gates.toml")
    try:
        with open(path, "rb") as f:
            registry = tomllib.load(f)
    except OSError as error:
        raise JitUnavailable(f"cannot read {path}: {error}") from error
    except tomllib.TOMLDecodeError as error:
        raise JitError(None, f"{path} is not valid TOML: {error}") from error
    for entry in registry.get("gates", []):
        if isinstance(entry, dict) and entry.get("key") == key.value:
            return entry
    raise JitError(None, f"{path} defines no gate {key.value!r}")


def gate_kind(definition):
    """Returns the typed kind of a gate definition.

    Only an executed command's run records the commit it ran at.
    """
    mode = parse_gate_mode(definition.get("mode"))
    checker = parse_checker_type((definition.get("checker") or {}).get("type"))
    if mode is GateMode.MANUAL:
        return GateKind.MANUAL
    if checker is CheckerType.EXEC:
        return GateKind.EXECUTED
    return GateKind.BUILTIN


def is_reused(run):
    derivation = parse_run_derivation((run.get("origin") or {}).get("derivation"))
    return derivation is RunDerivation.REUSED


def executing_run(key, run, *, executable="jit"):
    """Follows a run record's reused verdicts to the run that executed the
    checker, or None when a record on the way is absent."""
    seen = set()
    while is_reused(run):
        origin = run["origin"]
        source = (origin.get("source_issue"), origin.get("source_run"))
        if None in source or source in seen:
            return None
        seen.add(source)
        try:
            history = jit("gate", "status", source[0], "--all", "--gate", key.value,
                          executable=executable)
        except JitError as err:
            if err.code == "ISSUE_NOT_FOUND":
                return None
            raise
        source_run = parse_gate_run(history, source[1])
        if source_run is None or not source_run.recorded:
            return None
        run = source_run.fields
    return run


@dataclass(frozen=True)
class ExecutedVerdict:
    """The same run records inform gate counting and extraction reuse."""

    latest: dict
    executed: dict | None

    @property
    def failure(self):
        """Why the latest run and its origin do not establish a pass, if so."""
        status = parse_run_status(self.latest.get("status"))
        if not self.latest.get("run_id") or status is None:
            return "has no run"
        if status is not RunStatus.PASSED:
            return f"latest run {self.latest['run_id']} is {status.value}"
        if self.executed is None:
            return "the run that executed the checker is not found"
        origin = parse_run_status(self.executed.get("status"))
        if origin is not RunStatus.PASSED:
            return f"origin run {self.executed['run_id']} is {origin.value if origin else 'unknown'}"
        return None


def read_executed_verdict(issue_id, key):
    gate = parse_gate_run(jit("gate", "status", issue_id, key.value))
    run = gate.fields if gate.recorded else {}
    return ExecutedVerdict(run, executing_run(key, run) if run.get("run_id") else None)


ISSUE_COMMITS = "issue-commits"


def counts_by_issue_commits(definition):
    """Whether a gate's registry entry declares, under `reserved.counts_by`,
    that its verdict follows the issue's commits and not one commit."""
    return (definition.get("reserved") or {}).get("counts_by") == ISSUE_COMMITS


def _git_lines(*args):
    status, out, err = git(*args)
    if status != 0:
        raise GitError(err.strip())
    return [line for line in out.splitlines() if line]


def _git_paths(*args):
    """Runs git with `-z` and returns the NUL-separated paths it prints, so
    no path arrives in git's quoted form."""
    status, out, err = git(*args[:1], "-z", *args[1:])
    if status != 0:
        raise GitError(err.strip())
    return [path for path in out.split("\0") if path]


def is_ancestor(commit, ref):
    status, _, err = git("merge-base", "--is-ancestor", commit, ref)
    if status not in (0, 1):
        raise GitError(err.strip())
    return status == 0


def unlanded_merges(commit):
    """Lists merges and their parents on the first-parent path outside main."""
    return [
        line.split() for line in _git_lines(
            "rev-list", "--first-parent", "--merges", "--parents", commit, f"^{MAIN}"
        )
    ]


def merge_of_main(commit):
    """Finds a merge that `commit` reaches, through any parent, and `main` does
    not, whose non-first parent `main` reaches, if any."""
    merges = [line.split() for line in _git_lines(
        "rev-list", "--merges", "--parents", commit, f"^{MAIN}"
    )]
    for merge, _, *other_parents in merges:
        if any(is_ancestor(parent, MAIN) for parent in other_parents):
            return merge
    return None


def issue_commits(short_id, commit):
    """Lists non-merge commits of scope `jit:<short_id>` in reverse topological order."""
    tag = f"(jit:{short_id})"
    found = []
    for line in _git_lines(
        "log", "--reverse", "--topo-order", "--no-merges", "--fixed-strings",
        f"--grep={tag}", "--format=%H %s", commit
    ):
        sha, _, subject = line.partition(" ")
        scope, delimiter, _ = subject.partition(": ")
        if delimiter and scope.endswith(tag):
            found.append(sha)
    return found


def _commit_message(commit):
    status, out, err = git("log", "-1", "--format=%B", commit, as_text=False)
    if status != 0:
        raise GitError(os.fsdecode(err).strip())
    return out


def issue_commit_verdict(short_id, recorded, commit):
    """Returns (counts, detail) for a verdict that follows the issue's commits.

    Corresponding issue commits must be the same commit or a conflict-free
    replay with the same message. Unlanded first-parent merges must preserve
    the issue's files without hand resolution.
    """
    reviewed = issue_commits(short_id, recorded)
    if not reviewed:
        return False, (
            f"the reviewed commit holds no commit of jit:{short_id}, so the"
            " verdict counts only for that commit"
        )
    present = issue_commits(short_id, commit)
    if len(reviewed) != len(present):
        return False, f"issue commits differ in count: reviewed {len(reviewed)}, found {len(present)}"
    for old, new in zip(reviewed, present):
        if old == new:
            continue
        status, tree, err = git("merge-tree", "--write-tree", f"--merge-base={old}^",
                                f"{new}^", old)
        if status == 1:
            return False, f"issue commits differ: replay of {old} onto {new}^ conflicts"
        if status != 0:
            raise GitError(f"cannot replay {old} onto {new}^: {err.strip()}")
        if tree.strip() != _git_lines("rev-parse", f"{new}^{{tree}}")[0]:
            return False, f"issue commits differ: {new} has a different tree from the replay of {old}"
        if _commit_message(old) != _commit_message(new):
            return False, f"issue commits differ: {new} has a different message from {old}"
    merges = unlanded_merges(commit)
    if not merges:
        return True, f"issue patches identical ({len(reviewed)})"
    touched = set()
    for sha in present:
        touched.update(_git_paths("diff-tree", "--no-commit-id", "--name-only", "-r", sha))
    for merge, *parents in merges:
        resolved = hand_resolved(merge, parents, touched)
        if resolved:
            return False, (
                f"merge {merge} resolves {', '.join(resolved)} by hand,"
                " a file of the issue's commits"
            )
    return True, f"issue patches identical ({len(reviewed)})"


def hand_resolved(merge, parents, files):
    """Lists the `files` that `merge` does not take from the mechanical merge
    of its parents: those the mechanical merge leaves in conflict and those
    whose content in `merge` differs from its result. A merge of more than two
    parents has no mechanical replay, so every one of `files` it changes
    against its first parent counts."""
    if not files:
        return []
    specs = [f":(top,literal){path}" for path in sorted(files)]
    if len(parents) != 2:
        return sorted(_git_paths("diff-tree", "-r", "--name-only", "--no-renames",
                                 parents[0], merge, "--", *specs))
    status, out, err = git("merge-tree", "--write-tree", "-z", "--name-only", "--no-messages",
                           *parents)
    if status not in (0, 1):
        raise GitError(f"cannot replay merge {merge}: {err.strip()}")
    tree, *conflicted = [field for field in out.split("\0") if field]
    differing = _git_paths("diff-tree", "-r", "--name-only", "--no-renames", tree, merge,
                           "--", *specs)
    return sorted(files.intersection(conflicted).union(differing))


def pin_verdict_commit(issue_id, commit):
    """Keeps a recorded verdict's commit and ancestors reachable."""
    status, _, err = git("update-ref", f"{PIN_ROOT}/{issue_id[:8]}/{commit}", commit)
    if status != 0:
        raise GitError(f"cannot pin recorded commit {commit}: {err.strip()}")


def sweep_verdict_pins(report):
    """Removes terminal issues' pins and reports issues missing from the store."""
    by_issue = {}
    for ref in _git_lines("for-each-ref", "--format=%(refname)", PIN_ROOT):
        short_id, _, _ = ref.removeprefix(f"{PIN_ROOT}/").partition("/")
        by_issue.setdefault(short_id, []).append(ref)
    for short_id, refs in by_issue.items():
        try:
            issue = jit("issue", "show", short_id)
        except JitError as err:
            if err.code != "ISSUE_NOT_FOUND":
                raise
            report(f"keeping pins for issue {short_id}: issue not found")
            continue
        if issue.get("state") in ("done", "rejected"):
            status, _, err = git("update-ref", "--stdin",
                                 stdin="".join(f"delete {ref}\n" for ref in refs))
            if status != 0:
                raise GitError(f"cannot remove pins for issue {short_id}: {err.strip()}")


PATH_LIMIT = 20
SCAN_CHUNK = 256
COMMENT_PATH_LIMIT = 16


def _shown(paths):
    """Lists `paths`, at most PATH_LIMIT of them by name."""
    shown = ", ".join(paths[:PATH_LIMIT])
    if len(paths) > PATH_LIMIT:
        shown += f" and {len(paths) - PATH_LIMIT} more"
    return shown


def commit_exists(sha):
    return git("cat-file", "-e", f"{sha}^{{commit}}")[0] == 0


def input_pathspecs(inputs):
    """Git pathspecs for jit's input roots less exclusions, or None.

    jit excludes a path that matches an exclusion glob and everything below it;
    a git glob pathspec matches the path only, hence the second `/**` form.
    """
    roots = (inputs or {}).get("roots") or []
    if not roots:
        return None
    specs = [f":(top,literal){root}" for root in roots]
    for pattern in (inputs or {}).get("exclude") or []:
        pattern = pattern.rstrip("/")
        specs += [f":(top,exclude,glob){pattern}", f":(top,exclude,glob){pattern}/**"]
    return specs


def differing_paths(recorded, candidates, specs):
    """Maps each of `candidates` to the paths, within `specs` when given, at
    which it differs from `recorded`, comparing them all in one git process.
    A difference in Rust comments alone is no difference (`_beyond_comments`)."""
    args = ["diff-tree", "--stdin", "-r", "-z", "--name-only", "--no-renames"]
    if specs is not None:
        args += ["--", *specs]
    status, out, err = git(*args, stdin="".join(f"{c} {recorded}\n" for c in candidates))
    if status != 0:
        raise GitError(err.strip())
    found = {c: [] for c in candidates}
    current = None
    # Each differing pair prints its first commit, then its paths.
    for token in out.split("\0"):
        if token in found:
            current = token
        elif token and current is not None:
            found[current].append(token)
    return {c: _beyond_comments(recorded, c, paths) for c, paths in found.items()}


def _comment_line(line):
    text = line.strip()
    return not text or text.startswith("//")


def _beyond_comments(recorded, candidate, paths):
    """Returns `paths` unless every one is Rust source whose difference
    between the two commits lies in blank lines and `//` line comments, doc
    comments included; then returns none.

    One git process, run only for at most COMMENT_PATH_LIMIT Rust paths. A
    path added or removed differs.
    """
    if not paths or len(paths) > COMMENT_PATH_LIMIT:
        return paths
    if not all(path.endswith(".rs") for path in paths):
        return paths
    status, out, err = git("diff", "-U0", "--no-renames", "--no-color", "--no-ext-diff",
                           recorded, candidate, "--",
                           *(f":(top,literal){path}" for path in paths))
    if status != 0:
        raise GitError(err.strip())
    for line in out.splitlines():
        if line.startswith(("+++ ", "--- ")):
            if line[4:] == "/dev/null":
                return paths
        elif line.startswith(("+", "-")) and not _comment_line(line[1:]):
            return paths
    return []


def _input_verdicts(definition, recorded, candidates):
    """Returns (counts, detail) by the declared inputs for each of
    `candidates`; `recorded` is a commit of this repository."""
    specs = input_pathspecs(definition.get("inputs"))
    try:
        paths = differing_paths(recorded, [c for c in candidates if c != recorded], specs)
    except GitError as err:
        paths = err
    verdicts = []
    for candidate in candidates:
        if candidate == recorded:
            verdicts.append((True, "differing input paths: none"))
        elif isinstance(paths, GitError):
            verdicts.append((False, f"differing input paths: unknown, git diff failed: {paths}"))
        elif specs is not None and not paths[candidate]:
            verdicts.append((True, "declared inputs identical"))
        else:
            shown = _shown(paths[candidate]) or "none"
            if specs is None:
                verdicts.append((False, (
                    "no declared inputs, so it counts only for the recorded commit;"
                    f" differing paths: {shown}"
                )))
            else:
                verdicts.append((False, f"differing input paths: {shown}"))
    return verdicts


def verdict_counts(definition, short_id, recorded, commit):
    """Returns (counts, detail): whether an executed-command gate's verdict
    recorded at `recorded` counts for `commit` under the counting rule of the
    landing flow in `dev/index.md`. `short_id` names the issue."""
    if not recorded:
        return False, "differing input paths: unknown without a recorded commit"
    if recorded == commit:
        return True, "differing input paths: none"
    if not commit_exists(recorded):
        return False, (
            "differing input paths: unknown, the recorded commit is not in this"
            " repository"
        )
    if (definition.get("reserved") or {}).get("counts_for_descendants") is True:
        if is_ancestor(recorded, commit):
            return True, "reviewed commit is an ancestor"
    [(counts, detail)] = _input_verdicts(definition, recorded, [commit])
    if not counts and counts_by_issue_commits(definition):
        try:
            counts, detail = issue_commit_verdict(short_id, recorded, commit)
        except GitError as err:
            detail = f"issue commits: unknown, git failed: {err}"
    return counts, detail


def counting_commit(definition, short_id, recorded, ref):
    """Returns (commit, detail) for a commit reachable from `ref` for which
    the verdict recorded at `recorded` counts under `verdict_counts`, or
    (None, None) when there is none. `recorded` itself is returned, with no
    detail, when `ref` reaches it.

    Raises GitError when a git query fails. Compares every commit of `ref` by
    declared inputs, in one git process per SCAN_CHUNK commits, newest first.
    """
    if not commit_exists(recorded):
        return None, None
    if is_ancestor(recorded, ref):
        return recorded, None
    if input_pathspecs(definition.get("inputs")) is not None:
        reachable = _git_lines("rev-list", ref)
        for start in range(0, len(reachable), SCAN_CHUNK):
            chunk = reachable[start:start + SCAN_CHUNK]
            for candidate, (same, detail) in zip(
                chunk, _input_verdicts(definition, recorded, chunk)
            ):
                if same:
                    return candidate, detail
    if counts_by_issue_commits(definition):
        # A common ancestor holds no more issue commits than a merge base.
        # Merges reachable from main are outside the hand-resolution check.
        status, out, err = git("merge-base", "--all", recorded, ref)
        if status not in (0, 1):
            raise GitError(err.strip())
        for candidate in _git_lines("rev-list", ref, f"^{recorded}") + out.split():
            same, detail = issue_commit_verdict(short_id, recorded, candidate)
            if same:
                return candidate, detail
    return None, None


EMPTY_TREE = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
LEAN_CHECK = "scripts/verify-lean.sh"
LEAN_GATE = GateKey("verify-lean", GateKeyKind.REQUIRED)
LEAN_TAIL = 20


def parent_or_empty(commit):
    """The first parent of `commit`, or the empty tree for a root commit."""
    status, out, _ = git("rev-parse", "--verify", "--quiet", f"{commit}^1")
    return out.strip() if status == 0 else EMPTY_TREE


def landing_commit(short_id, ref, recorded_commits):
    """Returns (landing, base) for the issue's commits on `ref`, or (None, None).

    The local reflog identifies the update that brought the newest issue
    commit; a batch's update ends at the integration tip. Without that entry,
    the range ends at the newest recorded gate commit on the first-parent
    path that contains the newest issue commit, or at the commit that brought
    it to `ref`, and starts at the issue merge's first parent or the parent
    of the oldest issue commit for a linear landing.
    """
    commits = issue_commits(short_id, ref)
    if not commits:
        return None, None
    newest = commits[-1]
    # With --first-parent, --ancestry-path misses a merge whose second parent
    # is a descendant of `newest`, so the two walks are intersected.
    containing = set(_git_lines("rev-list", "--ancestry-path", f"{newest}..{ref}"))
    later = [commit for commit in _git_lines("rev-list", "--first-parent", f"{newest}..{ref}")
             if commit in containing]
    introduced = newest
    if later and parent_or_empty(later[-1]) != newest:
        introduced = later[-1]
    landing = next((commit for commit in later if commit in recorded_commits), introduced)
    containing_issue = {*later, introduced}
    updates = _git_lines("reflog", "show", "--format=%H", ref)
    parent = parent_or_empty(introduced)
    for tip, base in zip(updates, updates[1:]):
        if (tip in containing_issue and base not in containing_issue
                and parent != EMPTY_TREE and is_ancestor(base, parent)):
            return tip, base
    if _git_lines("rev-list", "--no-walk", "--merges", introduced):
        return landing, parent
    return landing, parent_or_empty(commits[0])


def _checkout_differences(commit, specs):
    return sorted(set(
        _git_paths("diff", "--name-only", "--no-renames", "HEAD", commit, "--", *specs)
        + _git_paths("diff", "--name-only", "--no-renames", commit, "--", *specs)
        + _git_paths("ls-files", "--others", "--exclude-standard", "--", *specs)))


def _drives_discovery(path):
    """Whether `path` is Cargo configuration, which decides the input list."""
    name = os.path.basename(path)
    return (name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")
            or path.startswith(".cargo/"))


def _lean_gate_verdict(verdict, commit, specs):
    """Returns (verified, reason): the commit at which the issue's `verify-lean`
    gate passed, when `specs` select no path that differs between it and
    `commit`, else None."""
    if verdict is None:
        return None, f"no {LEAN_GATE.value} gate"
    verified = verdict.executed.get("commit") if verdict.failure is None else None
    if not verified or not commit_exists(verified):
        return None, f"{LEAN_GATE.value} has no passing run here"
    paths = differing_paths(verified, [commit], specs)[commit]
    if paths:
        return None, f"{LEAN_GATE.value} passed at {verified}; differing inputs: {_shown(paths)}"
    return verified, f"{LEAN_GATE.value} passed at {verified}; inputs identical at {commit}"


def judge_extraction(base, commit, lean_verdict):
    """Returns (passes, label, detail) for the committed Lean extraction over
    the landing range base..commit. `lean_verdict` is None without a gate.

    The checkout must match the revision's script before running it to list
    inputs, and its Cargo configuration among the listed paths, which decides
    the list, before the list is trusted. If the range changes an input, a
    passing run of the issue's `verify-lean` gate at a commit identical to
    `commit` at every listed path passes the judgement. Otherwise the checkout
    must match `commit` at every listed path, and the freshness test fails for
    stale committed extraction or a missing Lean tool.
    """
    if not _git_paths("ls-tree", "--full-tree", "--name-only", commit, "--", LEAN_CHECK):
        return True, ExtractionLabel.ABSENT, f"{commit} holds no {LEAN_CHECK}"
    top = _git_lines("rev-parse", "--show-toplevel")[0]
    script = os.path.join(top, LEAN_CHECK)
    checkout_differs = f"the checkout {top} differs from {commit} at"
    checkout_hint = f"run the check from a checkout of {commit}"
    script_spec = f":(top,literal){LEAN_CHECK}"
    if not os.path.isfile(script) or _checkout_differences(commit, [script_spec]):
        return False, ExtractionLabel.FAILED, f"{checkout_differs} {LEAN_CHECK}; {checkout_hint}"
    status, out, err = run(["bash", script, "--inputs"])
    if status != 0:
        return False, ExtractionLabel.FAILED, (
            f"{LEAN_CHECK} --inputs exited {status}: {err.strip()}")
    specs = [f":(top,literal){path}" for path in out.splitlines() if path]
    differing = _checkout_differences(commit, specs)
    configuration = [path for path in differing if _drives_discovery(path)]
    if configuration:
        return False, ExtractionLabel.FAILED, (
            f"{checkout_differs} {_shown(configuration)}; {checkout_hint}"
        )
    changed = _git_paths("diff", "--name-only", "--no-renames", base, commit, "--", *specs)
    if not changed:
        return True, ExtractionLabel.UNCHANGED, f"{base}..{commit} changes no extraction input"
    verified, reuse = _lean_gate_verdict(lean_verdict, commit, specs)
    if verified:
        return True, ExtractionLabel.REUSED, f"{reuse}; changed inputs: {_shown(changed)}"
    if differing:
        return False, ExtractionLabel.FAILED, (
            f"changed inputs: {_shown(changed)}; {checkout_differs} {_shown(differing)};"
            f" {checkout_hint}; {reuse}"
        )
    proc = subprocess.run(["bash", script], stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True)
    if proc.returncode == 0:
        return True, ExtractionLabel.FRESH, (
            f"{LEAN_CHECK} passed at {commit}; changed inputs: {_shown(changed)}; {reuse}")
    tail = "".join(f"\n    {line}" for line in proc.stdout.splitlines()[-LEAN_TAIL:])
    return False, ExtractionLabel.FAILED, (
        f"{LEAN_CHECK} exited {proc.returncode} at {commit}; changed inputs:"
        f" {_shown(changed)}; {reuse}{tail}"
    )
