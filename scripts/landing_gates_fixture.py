"""Recorded jit output and a scratch harness for the landing scripts' self-tests.

A stand-in `jit` on PATH replays `--json` output shaped like jit 1.0.0's, a
scratch store holds `gates.toml`, and scratch git history lives under $TMPDIR.
jit itself never runs.
"""

import json
import os
import re
import shutil
import subprocess
import sys

from landing_gates import (
    CheckerType,
    GateKeyKind,
    GateMode,
    RunDerivation,
    RunStatus,
    parse_gate_key,
)

ISSUE = "051c2ade-1d12-4fb7-bcd7-69a02900c6e4"
SOURCE_ISSUE = "a57cb8d0-29fc-4f05-a3a3-58142532b5bf"

STAND_IN = """#!{python}
import json, os, sys
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixture.json")) as f:
    calls = json.load(f)
reply = calls.get(" ".join(sys.argv[1:]))
if reply is None:
    print("stand-in jit: no fixture for " + " ".join(sys.argv[1:]), file=sys.stderr)
    sys.exit(97)
sys.stdout.write(reply["out"])
sys.exit(reply["rc"])
"""

# Gate definitions as `gates.toml` entries.
DEFINITIONS = {
    "ci": {
        "checker": {"command": "./ci.sh", "env": {}, "pass_context": False,
                    "timeout_seconds": 30, "type": CheckerType.EXEC.value},
        "description": "ci",
        "inputs": {"exclude": ["src/**/skip*.md", "**/target"], "roots": ["src"]},
        "key": "ci", "mode": GateMode.AUTO.value, "priority": 100,
        "reserved": {}, "stage": "postcheck", "title": "ci", "version": 1,
    },
    "plain": {
        "checker": {"command": "./plain.sh", "env": {}, "pass_context": False,
                    "timeout_seconds": 30, "type": CheckerType.EXEC.value},
        "description": "plain", "key": "plain",
        "mode": GateMode.AUTO.value, "priority": 100, "reserved": {}, "stage": "postcheck",
        "title": "plain", "version": 1,
    },
    "rev": {
        "checker": {"command": "./review.sh", "env": {}, "pass_context": True,
                    "timeout_seconds": 30, "type": CheckerType.EXEC.value},
        "description": "rev", "key": "rev",
        "mode": GateMode.AUTO.value, "priority": 100,
        "reserved": {"counts_by": "issue-commits"}, "stage": "postcheck",
        "title": "rev", "version": 1,
    },
    "verify-lean": {
        "checker": {"command": "./scripts/verify-lean.sh", "env": {}, "pass_context": False,
                    "timeout_seconds": 30, "type": CheckerType.EXEC.value},
        "description": "verify-lean", "key": "verify-lean",
        "mode": GateMode.AUTO.value, "priority": 100, "reserved": {}, "stage": "postcheck",
        "title": "verify-lean", "version": 1,
    },
    "att": {
        "description": "att", "key": "att",
        "mode": GateMode.MANUAL.value, "priority": 100, "reserved": {}, "stage": "postcheck",
        "title": "att", "version": 1,
    },
    "val": {
        "checker": {"type": CheckerType.ISSUE_VALIDATION.value}, "description": "val", "key": "val",
        "mode": GateMode.AUTO.value, "priority": 100, "reserved": {},
        "stage": "postcheck", "title": "val", "version": 1,
    },
}


def run_id(n):
    return f"00000000-0000-4000-8000-{n:012d}"


def executed(key, commit, n, status=RunStatus.PASSED):
    record = {
        "by": "auto:executor", "command": DEFINITIONS[key]["checker"]["command"],
        "completed_at": "2026-11-15T16:56:20.547212530+00:00", "duration_ms": 100,
        "evaluation_stability": "stable",
        "key": key, "origin": {"derivation": RunDerivation.EXECUTED.value},
        "run_id": run_id(n),
        "stage": "postcheck", "started_at": "2026-11-15T16:56:20.446969674+00:00",
        "status": status.value, "stderr": "", "stdout": "",
    }
    if status is not RunStatus.ERROR:
        record["exit_code"] = 0 if status is RunStatus.PASSED else 1
    if commit is not None:
        record.update(branch="main", commit=commit)
        if "inputs" in DEFINITIONS[key]:
            record["inputs_digest"] = "0" * 64
    return record


def errored(key, commit, n):
    """An executed run the runner could not complete, as jit records a timeout."""
    record = executed(key, commit, n, RunStatus.ERROR)
    record["termination"] = {"cause": "timeout", "timeout_seconds": 30}
    return record


def reused(key, source_run, n, status=RunStatus.PASSED):
    return {
        "by": "auto:executor", "command": DEFINITIONS[key]["checker"]["command"],
        "completed_at": "2026-11-15T16:56:25.983604318+00:00", "duration_ms": 0,
        "evaluation_stability": "stable", "key": key,
        "origin": {"derivation": RunDerivation.REUSED.value, "source_issue": SOURCE_ISSUE,
                   "source_run": source_run},
        "run_id": run_id(n), "stage": "postcheck",
        "started_at": "2026-11-15T16:56:25.983604318+00:00", "status": status.value,
        "stderr": "", "stdout": "",
    }


def attested(n, status=RunStatus.PASSED):
    return {
        "by": "human:tester", "command": "",
        "completed_at": "2026-11-15T16:56:20.685430347+00:00",
        "evaluation_stability": "stable", "key": "att", "origin": {"derivation": RunDerivation.ATTESTED.value},
        "run_id": run_id(n), "stage": "postcheck",
        "started_at": "2026-11-15T16:56:20.685430347+00:00", "status": status.value,
        "stderr": "",
    }


def builtin(n, status=RunStatus.PASSED):
    return {
        "by": "auto:executor", "command": "builtin:issue_validation",
        "completed_at": "2026-11-15T16:56:20.675045339+00:00", "duration_ms": 1,
        "evaluation_stability": "stable", "exit_code": 0 if status is RunStatus.PASSED else 1,
        "findings": {"findings": [], "summary": "Built-in validation", "verdict": "pass"},
        "key": "val",
        "origin": {"derivation": RunDerivation.EXECUTED.value}, "run_id": run_id(n),
        "stage": "postcheck", "started_at": "2026-11-15T16:56:20.673611481+00:00",
        "status": status.value, "stderr": "",
    }


def not_run(key, absent_run=None, status=RunStatus.PENDING):
    """The entry jit lists for a gate without a run record.

    `absent_run` is the run id the gate's state names when its record is
    missing from this machine.
    """
    entry = {"key": key, "status": status.value}
    if absent_run is not None:
        entry["run_id"] = absent_run
    return entry


def envelope(results, issue=ISSUE):
    """A `jit gate status ... --json` reply listing `results`."""
    return {"count": len(results),
            "message": f"{len(results)} gate result(s) listed for issue {issue}",
            "results": results}


def latest(run):
    """The reply of `jit gate status <issue> <key> --json`.

    None lists no entry, which jit never prints for this view.
    """
    return reply(envelope([] if run is None else [run]))


def toml_value(value):
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, str)):
        return json.dumps(value)
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(v) for v in value) + "]"
    return "{" + ", ".join(f"{k} = {toml_value(v)}" for k, v in value.items()) + "}"


def gates_toml(definitions):
    """Serializes `definitions` as the `[[gates]]` array of a registry."""
    return "".join(
        "[[gates]]\n" + "".join(f"{k} = {toml_value(v)}\n" for k, v in d.items()) + "\n"
        for d in definitions.values())


def reply(data, rc=0):
    return {"out": json.dumps(data, indent=2) + "\n", "rc": rc}


def fixture(runs, history=None, ref=None, state="ready", *, issue_id=ISSUE):
    """Calls for `issue_id`, shown as `ref` or its short ID, with gates `runs`.

    `runs` maps a gate key to its latest run, or to None for a reply that
    lists no entry; the `landed` gate's run is absent, so a script that
    queries it fails. `history` maps a gate key to the source issue's runs,
    newest first.
    """
    issue = {
        "assignee": None, "id": issue_id, "short_id": issue_id[:8], "state": state,
        "title": "t", "description": "d", "labels": [], "dependencies": [],
        "gates": [
            {"exit_code": r.get("exit_code"), "key": k,
             "last_run_at": r.get("started_at"),
             "status": r.get("status", RunStatus.PENDING.value)}
            for k, r in ((k, r or {}) for k, r in runs.items())
        ],
    }
    if ref is None:
        ref = issue_id[:8]
    calls = {f"issue show {ref} --json": reply(issue)}
    for key, run in runs.items():
        if parse_gate_key(key).kind is GateKeyKind.LANDED:
            continue
        calls[f"gate status {issue_id} {key} --json"] = latest(run)
    for key, results in (history or {}).items():
        calls[f"gate status {SOURCE_ISSUE} --all --gate {key} --json"] = reply(
            envelope(results, SOURCE_ISSUE))
    return calls


class Harness:
    """Runs `script`, or the one `check` names, in a scratch repository with
    the stand-in jit on PATH.

    The caller's git and JIT_* settings are dropped; JIT_DATA_DIR names the
    scratch store.
    """

    def __init__(self, tmp, script):
        self.script = script
        self.repo = os.path.join(tmp, "repo")
        self.bin = os.path.join(tmp, "bin")
        self.bare_bin = os.path.join(tmp, "bare-bin")
        self.store = os.path.join(tmp, "store")
        os.makedirs(self.bin)
        os.makedirs(self.bare_bin)
        os.makedirs(self.store)
        self.write_gates(gates_toml(DEFINITIONS))
        stand_in = os.path.join(self.bin, "jit")
        with open(stand_in, "w") as f:
            f.write(STAND_IN.format(python=sys.executable))
        os.chmod(stand_in, 0o755)
        for name in ("git",):
            os.symlink(shutil.which(name), os.path.join(self.bin, name))
            os.symlink(shutil.which(name), os.path.join(self.bare_bin, name))
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("GIT_", "JIT_")) and k != "PATH"}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

    def write_gates(self, text):
        with open(os.path.join(self.store, "gates.toml"), "w") as f:
            f.write(text)

    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid",
             "-c", "commit.gpgsign=false", *args],
            cwd=self.repo, env={**self.env, "PATH": self.bin}, check=True,
            capture_output=True, text=True).stdout.strip()

    def commit(self, files, parent=None, message="c"):
        if parent:
            self.git("checkout", "-q", "--detach", parent)
        for path, text in files.items():
            full = os.path.join(self.repo, path)
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "w") as f:
                f.write(text)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def merge(self, ours, theirs, message, resolution=None):
        self.git("checkout", "-q", "--detach", ours)
        if resolution is None:
            self.git("merge", "-q", "--no-ff", "-m", message, theirs)
            return self.git("rev-parse", "HEAD")
        try:
            self.git("merge", "-q", "--no-ff", "--no-commit", theirs)
        except subprocess.CalledProcessError:
            return self.commit(resolution, message=message)
        raise AssertionError("expected a merge conflict")

    def check(self, calls, *args, jit_on_path=True, env=None, script=None, path=None):
        """Runs the script; `path` replaces the PATH of the stand-in jit and git."""
        with open(os.path.join(self.bin, "fixture.json"), "w") as f:
            json.dump(calls, f)
        env = {**self.env, "JIT_DATA_DIR": self.store, **(env or {}),
               "PATH": path or (self.bin if jit_on_path else self.bare_bin)}
        proc = subprocess.run([sys.executable, "-B", script or self.script, *args],
                              cwd=self.repo, env=env, capture_output=True, text=True)
        return proc.returncode, proc.stdout, proc.stderr


VERIFY_LEAN = os.path.join(os.path.dirname(os.path.abspath(__file__)), "verify-lean.sh")

# Stand-in Charon: the extraction of a crate is the digest of its sources.
CHARON = """#!{python}
import hashlib, json, os, sys
from pathlib import Path
args = sys.argv[1:]
crate = Path(args[args.index("--manifest-path") + 1]).parent
digest = hashlib.sha256()
for path in sorted((crate / "src").rglob("*.rs")):
    digest.update(path.read_bytes())
dest = Path(args[args.index("--dest-file") + 1])
dest.write_text(digest.hexdigest() + "\\n")
# Report the build as Cargo does, with dep-info naming the crate's sources.
rlib = dest.parent / "deps" / ("lib" + crate.name.replace("-", "_") + ".rlib")
rlib.parent.mkdir(exist_ok=True)
sources = " ".join(str(p) for p in sorted((crate / "src").rglob("*.rs")))
rlib.with_suffix(".d").write_text(str(rlib) + ": " + sources + "\\n")
print(json.dumps(dict(reason="compiler-artifact", filenames=[str(rlib)])))
"""

# Stand-in Aeneas: every generated file holds the extraction it translates.
AENEAS = """#!{python}
import sys
from pathlib import Path
dest, llbc = Path(sys.argv[sys.argv.index("-dest") + 1]), Path(sys.argv[-1])
for name in ("Types", "Funs", "FunsExternal_Template", "TypesExternal_Template"):
    (dest / (name + ".lean")).write_text(llbc.read_text())
"""


def manifest(name, *dependencies):
    deps = "".join(f'{d} = {{ path = "../{d}" }}\n' for d in dependencies)
    return (f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
            f"\n[dependencies]\n{deps}")


class LeanRepository:
    """A scratch repository whose committed extraction the real
    `scripts/verify-lean.sh` checks with stand-in Charon and Aeneas.

    The extracted crates and the scripts the check runs are those the
    `*_MANIFEST` and `scripts/` assignments of `verify-lean.sh` name.
    gf2-core depends on gf2-kernels-simd, which the extraction script names
    nowhere, and gf2-algebra on gf2-core. `other/` lies outside every input.
    """

    def __init__(self, h, tmp):
        self.h = h
        self.tools = os.path.join(tmp, "lean-tools")
        tool_bin = os.path.join(self.tools, "bin")
        os.makedirs(tool_bin)
        for name, text in (("charon", CHARON), ("charon-driver", CHARON), ("aeneas", AENEAS)):
            path = os.path.join(tool_bin, name)
            with open(path, "w") as f:
                f.write(text.format(python=sys.executable))
            os.chmod(path, 0o755)
        self.path = f"{h.bin}:{os.environ['PATH']}"
        self.env = {"LEAN_TOOLS_DIR": self.tools}
        os.makedirs(h.repo)
        h.git("init", "-q", "--initial-branch=main")
        with open(VERIFY_LEAN) as f:
            verify = f.read()
        files = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\nresolver = "2"\n',
            ".gitignore": "/target/\n",
            "crates/gf2-kernels-simd/Cargo.toml": manifest("gf2-kernels-simd"),
            "crates/gf2-kernels-simd/src/lib.rs": "// kernels\n",
            "scripts/verify-lean.sh": verify,
            "proofs/Gf2Core/FunsExternal.lean": "-- hand-maintained\n",
            "proofs/Gf2Algebra/FunsExternal.lean": "",
            "other/x": "x\n",
        }
        dependencies = {"gf2-core": ("gf2-kernels-simd",), "gf2-algebra": ("gf2-core",)}
        for crate in re.findall(r'^[A-Z_]+_MANIFEST="crates/([^/"]+)/Cargo.toml"$', verify, re.M):
            files[f"crates/{crate}/Cargo.toml"] = manifest(crate, *dependencies.get(crate, ()))
            files[f"crates/{crate}/src/lib.rs"] = f"// {crate}\n"
        for script in re.findall(r'^[A-Z_]+="(scripts/[^"]+)"$', verify, re.M):
            files[script] = ""
        files["scripts/lake-build-strict.sh"] = "#!/bin/sh\necho 'stand-in lake build'\n"
        h.commit(files)
        for script in ("verify-lean.sh", "lake-build-strict.sh"):
            os.chmod(os.path.join(h.repo, "scripts", script), 0o755)
        self.regenerate()
        self.base = h.commit({}, message="chore(jit:none): extraction")

    def verify(self, *args):
        return subprocess.run(["bash", "scripts/verify-lean.sh", *args], cwd=self.h.repo,
                              env={**self.h.env, **self.env, "PATH": self.path},
                              capture_output=True, text=True)

    def regenerate(self):
        proc = self.verify("--regenerate")
        if proc.returncode != 0:
            raise AssertionError(f"regeneration failed:\n{proc.stdout}{proc.stderr}")

    def change(self, path, message, regenerate=False, parent=None):
        """Commits a change of `path`, with the extraction regenerated when asked."""
        self.h.commit({path: f"// {message}\n"}, parent=parent)
        if regenerate:
            self.regenerate()
        self.h.git("add", "-A")
        self.h.git("commit", "-q", "--amend", "-m", message)
        return self.h.git("rev-parse", "HEAD")

    def check(self, calls, *args, **kwargs):
        env = {**self.env, **kwargs.pop("env", {})}
        return self.h.check(calls, *args, env=env, path=self.path, **kwargs)


FAILURES = []


def expect(label, condition, detail=""):
    if not condition:
        FAILURES.append(f"{label}: {detail}")


def expect_status(label, result, status, *needles, absent=()):
    rc, out, err = result
    text = out + err
    expect(label, rc == status, f"exit {rc}, expected {status}\n{text}")
    for needle in needles:
        expect(label, needle in text, f"missing {needle!r}\n{text}")
    for needle in absent:
        expect(label, needle not in text, f"unexpected {needle!r}\n{text}")


def expect_lean_fallback(tip, end, refusal, check):
    """A fresh extraction does not satisfy a missing or failed required gate."""
    key = "verify-lean"
    for label, run, history in (
            ("failed", executed(key, tip, 5, RunStatus.FAILED), None),
            ("missing", not_run(key, run_id(5), RunStatus.PASSED), None),
            ("failed origin", reused(key, run_id(10), 5),
             {key: [executed(key, tip, 10, RunStatus.FAILED)]})):
        expect_status(f"{label} verify-lean run", check({key: run}, history), 1,
                      f"{key}: {refusal}", "lean extraction: fresh",
                      f"scripts/verify-lean.sh passed at {end}",
                      "verify-lean has no passing run here", absent=("lean extraction: reused",))


def report(name):
    """Prints the failures and returns the exit status."""
    if FAILURES:
        for failure in FAILURES:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print(f"{name} self-test: ok")
    return 0
