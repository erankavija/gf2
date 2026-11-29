"""Gate reading shared by scripts/check-landing and scripts/check-landed.

Runs `jit ... --json` from PATH with the caller's environment, reads gate
definitions from the store's `gates.toml`, classifies a definition by how its
verdict is reached, and follows a reused verdict to the run that executed the
checker. The store is `JIT_DATA_DIR` when set, otherwise `.jit` under the
checkout's top level.
"""

import json
import os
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


def run(argv):
    """Returns (exit status, standard output, standard error) as text."""
    with subprocess.Popen(
        argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
    ) as proc:
        out, err = proc.communicate()
    return proc.returncode, out, err


def jit(*args):
    try:
        status, out, err = run(["jit", *args, "--json"])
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


def git(*args):
    return run(["git", *args])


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


def executing_run(key, run):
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
            history = jit("gate", "status", source[0], "--all", "--gate", key.value)
        except JitError as err:
            if err.code == "ISSUE_NOT_FOUND":
                return None
            raise
        source_run = parse_gate_run(history, source[1])
        if source_run is None or not source_run.recorded:
            return None
        run = source_run.fields
    return run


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


def issue_commits(short_id, commit):
    """The non-merge commits reachable from `commit` whose subject scope is
    `jit:<short_id>`."""
    tag = f"(jit:{short_id})"
    found = set()
    for line in _git_lines(
        "log", "--no-merges", "--fixed-strings", f"--grep={tag}", "--format=%H %s", commit
    ):
        sha, _, subject = line.partition(" ")
        if subject.split(": ", 1)[0].endswith(tag):
            found.add(sha)
    return frozenset(found)


def issue_commit_verdict(short_id, recorded, commit):
    """Returns (counts, detail) for a verdict that follows the issue's commits.

    The verdict recorded at `recorded` counts for `commit` when both hold the
    same commits of the issue and no merge on the first-parent path between
    them resolves, by hand, a file those commits touch. Merging other work in
    keeps it; a new, amended or dropped issue commit ends it.
    """
    reviewed = issue_commits(short_id, recorded)
    if not reviewed:
        return False, (
            f"the reviewed commit holds no commit of jit:{short_id}, so the"
            " verdict counts only for that commit"
        )
    present = issue_commits(short_id, commit)
    if reviewed != present:
        changes = [f"added {sha}" for sha in sorted(present - reviewed)]
        changes += [f"absent {sha}" for sha in sorted(reviewed - present)]
        return False, "issue commits differ: " + ", ".join(changes)
    touched = set()
    for sha in reviewed:
        touched.update(_git_lines("diff-tree", "--no-commit-id", "--name-only", "-r", sha))
    for merge in _git_lines("rev-list", "--merges", "--first-parent", f"{recorded}..{commit}"):
        resolved = touched.intersection(
            _git_lines("diff-tree", "--cc", "--no-commit-id", "--name-only", "-r", merge)
        )
        if resolved:
            return False, (
                f"merge {merge} resolves {', '.join(sorted(resolved))} by hand,"
                " a file of the issue's commits"
            )
    return True, f"issue commits identical ({len(reviewed)})"
