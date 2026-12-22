#!/usr/bin/env python3
"""Behavioral test for scripts/check-landed.

A stand-in `jit` on PATH replays recorded `--json` output shaped like jit
1.0.0's; scratch git history lives under $TMPDIR. jit itself never runs.
"""

import os
import shutil
import sys
import tempfile

from landing_gates_fixture import (
    DEFINITIONS, ISSUE, SOURCE_ISSUE, Harness, LeanRepository, attested, builtin, errored,
    executed, expect, expect_lean_fallback, expect_status, fixture, gates_toml, latest, not_run,
    report, reply, reused, run_id)
from landing_gates import GitError, LEAN_CHECK, RunStatus, require_git_version

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-landed")
CHECK_LANDING = os.path.join(os.path.dirname(SCRIPT), "check-landing")
LANDED = "check-landed: every executed run's verdict counts on main"
NO_COUNTING = "main reaches no commit for which its verdict counts"
NONE_JUDGED = "no executed-command gate, so no commit was judged"
ISSUE_ENV = {"JIT_ISSUE_ID": ISSUE}


def main():
    try:
        require_git_version()
    except GitError as err:
        sys.exit(f"check-landed self-test: {err}")
    tmp = tempfile.mkdtemp(prefix="check-landed-test.", dir=os.environ.get("TMPDIR"))
    try:
        run_cases(Harness(tmp, SCRIPT))
        rebased_cases(Harness(os.path.join(tmp, "rebased"), SCRIPT))
        lean = os.path.join(tmp, "lean")
        lean_cases(LeanRepository(Harness(lean, SCRIPT), lean))
        for regenerate in (False, True):
            batch = os.path.join(tmp, f"batch-{regenerate}")
            lean_batch_cases(LeanRepository(Harness(batch, SCRIPT), batch), regenerate)
            stack = os.path.join(tmp, f"stack-{regenerate}")
            lean_stack_cases(LeanRepository(Harness(stack, SCRIPT), stack), regenerate)
    finally:
        shutil.rmtree(tmp)
    return report("check-landed")


def run_cases(h):
    os.makedirs(h.repo)
    h.git("init", "-q")
    merged = h.commit({"src/a": "a\n"})
    on_main = h.commit({"src/a": "b\n"})
    unmerged = h.commit({"src/a": "c\n"})
    h.git("checkout", "-q", "--detach")
    h.git("branch", "-f", "main", on_main)
    absent = "f" * 40

    def check(runs, *args, history=None, **kwargs):
        kwargs.setdefault("env", ISSUE_ENV)
        return h.check(fixture(runs, history, ref=ISSUE), *args, **kwargs)

    all_kinds = {"ci": executed("ci", merged, 1), "plain": executed("plain", on_main, 2),
                 "att": attested(3), "val": builtin(4)}

    # REQ-01, REQ-02: executed runs on main pass; manual and built-in are listed.
    result = check(all_kinds)
    expect_status("all on main", result, 0, LANDED, f"ci: on main: ran at {merged}",
                  f"plain: on main: ran at {on_main}",
                  "att: attested; imposes no condition",
                  "val: store-judged; imposes no condition", absent=("not landed",))

    # The gate does not judge itself: its definition and run are never queried.
    result = check(dict(all_kinds, landed=not_run("landed")))
    expect_status("landed not judged", result, 0, LANDED, absent=("  landed:",))

    # REQ-01: a commit that is not an ancestor of main fails, naming the gate.
    result = check(dict(all_kinds, ci=executed("ci", unmerged, 1)))
    expect_status("unmerged commit", result, 1, "check-landed: not landed: ci\n",
                  f"ci: not landed: commit {unmerged} of run {run_id(1)} is not on main",
                  f"plain: on main: ran at {on_main}", absent=(LANDED,))

    # REQ-01: a commit unknown to this repository is not on main.
    result = check(dict(all_kinds, plain=executed("plain", absent, 2)))
    expect_status("unknown commit", result, 1, "check-landed: not landed: plain\n",
                  f"plain: not landed: commit {absent}", absent=(LANDED,))

    # REQ-01, REQ-06: an executed run that records no commit fails, naming it.
    result = check(dict(all_kinds, ci=executed("ci", None, 1)))
    expect_status("no commit", result, 1, "check-landed: not landed: ci\n",
                  f"ci: not landed: run {run_id(1)} records no commit",
                  absent=(LANDED,))

    # Every failing gate is named.
    result = check(dict(all_kinds, ci=executed("ci", unmerged, 1),
                        plain=executed("plain", None, 2)))
    expect_status("two gates", result, 1, "check-landed: not landed: ci, plain\n",
                  absent=(LANDED,))

    # An executed-command gate that never ran records no commit.
    result = check(dict(all_kinds, ci=not_run("ci")))
    expect_status("never run", result, 1, "check-landed: not landed: ci\n",
                  "ci: not landed: has no run, so no commit is recorded",
                  absent=(LANDED,))
    # A run whose record another machine wrote is listed without its record.
    result = check(dict(all_kinds, ci=not_run("ci", run_id(1), RunStatus.PASSED)))
    expect_status("record absent", result, 1, "check-landed: not landed: ci\n",
                  "ci: not landed: has no run, so no commit is recorded",
                  absent=(LANDED,))
    # Manual and built-in gates impose no condition, with or without a record.
    result = check(dict(all_kinds, att=not_run("att", run_id(3), RunStatus.PASSED),
                        val=not_run("val", run_id(4), RunStatus.PASSED)))
    expect_status("no-commit gates record absent", result, 0, LANDED,
                  "att: attested; imposes no condition",
                  "val: store-judged; imposes no condition")
    # jit lists a gate the issue does not require as pending, never as passed.
    calls = fixture(all_kinds, ref=ISSUE)
    calls[f"gate status {ISSUE} ci --json"] = latest(not_run("ci"))
    expect_status("unrequired gate", h.check(calls, env=ISSUE_ENV), 1,
                  "ci: not landed: has no run, so no commit is recorded", absent=(LANDED,))
    # jit lists an entry for every gate, so an empty list is an error.
    expect_status("no entry listed", check(dict(all_kinds, ci=None)), 2,
                  "listed no entry for the gate", absent=(LANDED,))

    # The superseded single-object reply is refused at the jit boundary.
    calls = fixture(all_kinds, ref=ISSUE)
    calls[f"gate status {ISSUE} ci --json"] = reply(executed("ci", merged, 1))
    expect_status("single-object reply", h.check(calls, env=ISSUE_ENV), 2,
                  "printed no results list", absent=(LANDED,))

    # REQ-01, REQ-06: a reused verdict is judged by the run that executed it.
    history = {"ci": [reused("ci", run_id(10), 11), executed("ci", merged, 10)]}
    result = check(dict(all_kinds, ci=reused("ci", run_id(10), 5)), history=history)
    expect_status("reused on main", result, 0, LANDED,
                  f"ci: on main: ran at {merged} via origin run {run_id(10)}")
    history = {"ci": [reused("ci", run_id(10), 11), executed("ci", merged, 10),
                       errored("ci", unmerged, 12)]}
    result = check(dict(all_kinds, ci=reused("ci", run_id(10), 5)), history=history)
    expect_status("reused origin history with error", result, 0, LANDED,
                  f"ci: on main: ran at {merged} via origin run {run_id(10)}")
    # No commit of main holds the origin's inputs.
    history = {"ci": [executed("ci", unmerged, 10)]}
    result = check(dict(all_kinds, ci=reused("ci", run_id(10), 5)), history=history)
    expect_status("reused unmerged", result, 1, "check-landed: not landed: ci\n",
                  f"commit {unmerged} of run {run_id(10)} is not on main", NO_COUNTING,
                  absent=(LANDED,))
    history = {"ci": [executed("ci", merged, 12)]}
    result = check(dict(all_kinds, ci=reused("ci", run_id(10), 5)), history=history)
    expect_status("reused origin missing", result, 1, "check-landed: not landed: ci\n",
                  f"ci: not landed: the run that executed the checker for run"
                  f" {run_id(5)} is not found", absent=(LANDED,))

    # REQ-02, REQ-06: no executed-command gate passes with nothing judged,
    # whatever the manual and built-in runs say.
    result = check({"att": attested(3, RunStatus.FAILED), "val": builtin(4)})
    expect_status("no executed gate", result, 0, NONE_JUDGED,
                  "att: attested; imposes no condition",
                  "val: store-judged; imposes no condition", absent=(LANDED,))
    result = check({"landed": not_run("landed")})
    expect_status("only landed", result, 0, NONE_JUDGED)

    # Errors: no issue in the environment, jit unavailable, issue missing.
    expect_status("no issue", check(all_kinds, env={}), 64, "JIT_ISSUE_ID",
                  absent=(LANDED,))
    expect_status("arguments", check(all_kinds, "x"), 64, "usage", absent=(LANDED,))
    expect_status("jit unavailable", check(all_kinds, jit_on_path=False), 2,
                  "cannot run jit", absent=(LANDED,))
    not_found = {f"issue show {ISSUE} --json": reply(
        {"error": {"code": "ISSUE_NOT_FOUND", "message": f"Issue not found: {ISSUE}",
                   "details": {"issue_id": ISSUE}}}, rc=3)}
    result = h.check(not_found, env=ISSUE_ENV)
    expect_status("issue not found", result, 2, "issue not found", absent=(LANDED,))

    # Gate definitions come from the store's gates.toml.
    h.write_gates("[[gates]\n")
    expect_status("malformed registry", check(all_kinds), 2, "not valid TOML",
                  absent=(LANDED,))
    h.write_gates(gates_toml({k: v for k, v in DEFINITIONS.items() if k != "val"}))
    expect_status("gate not in registry", check(all_kinds), 2, "defines no gate 'val'",
                  absent=(LANDED,))
    h.write_gates(gates_toml(DEFINITIONS))
    no_store = {**ISSUE_ENV, "JIT_DATA_DIR": os.path.join(h.store, "absent")}
    expect_status("store missing", check(all_kinds, env=no_store), 2,
                  "cannot read", absent=(LANDED,))


def rebased_cases(h):
    os.makedirs(h.repo)
    h.git("init", "-q", "--initial-branch=main")
    short = ISSUE[:8]
    tag = f"(jit:{short})"
    base = h.commit({"src/a": "a\n", "other/x": "x\n"})
    reviewed = h.commit({"src/a": "issue\n"}, parent=base, message=f"fix{tag}: work")
    main = h.commit({"other/x": "main\n"}, parent=base, message="fix(jit:none): main")
    h.git("branch", "-f", "main", main)
    h.git("checkout", "-q", "--detach", reviewed)
    h.git("rebase", "main")
    rebased = h.git("rev-parse", "HEAD")
    expect("rebased tip differs from reviewed tip", rebased != reviewed)

    runs = {"ci": reused("ci", run_id(10), 1), "rev": executed("rev", reviewed, 2),
            "att": attested(3), "val": builtin(4)}
    history = {"ci": [executed("ci", reviewed, 10)]}

    def landing(revision, gate_runs=runs):
        return h.check(fixture(gate_runs, history), short, revision, script=CHECK_LANDING)

    def landed(gate_runs=runs):
        return h.check(fixture(gate_runs, history, ref=ISSUE), env=ISSUE_ENV)

    expect_status("rebased: landing", landing(rebased), 0, "every required verdict counts",
                  "ci: counts", "declared inputs identical", "rev: counts",
                  "issue patches identical (1)")
    expect_status("rebased: before the merge", landed(), 1,
                  "check-landed: not landed: ci, rev\n",
                  f"commit {reviewed} of run {run_id(10)} is not on main", NO_COUNTING,
                  absent=(LANDED,))
    merged = h.merge(main, rebased, f"chore{tag}: merge issue")
    expect("landing merge preserves the rebased tree and parents",
           h.git("rev-parse", f"{merged}^{{tree}}") == h.git("rev-parse", f"{rebased}^{{tree}}")
           and h.git("rev-parse", f"{merged}^1", f"{merged}^2").splitlines() == [main, rebased])
    h.git("branch", "-f", "main", merged)
    expect_status("rebased: after the merge", landed(), 0, LANDED,
                  f"ci: on main: ran at {reviewed} via origin run {run_id(10)};"
                  f" counts for {merged} on main: declared inputs identical",
                  f"rev: on main: ran at {reviewed}; counts for {merged} on main:"
                  " issue patches identical (1)")

    plain = dict(runs, plain=executed("plain", reviewed, 5))
    expect_status("rebased: no inputs, landing", landing(rebased, plain), 1,
                  "plain: refused", "no declared inputs")
    expect_status("rebased: no inputs, landed", landed(plain), 1,
                  "check-landed: not landed: plain\n", NO_COUNTING, absent=(LANDED,))

    # A descendant's review can count at the merge base.
    later = h.commit({"other/y": "y\n"}, parent=rebased, message="fix(jit:none): later")
    h.git("branch", "-f", "main", rebased)
    review = {"rev": executed("rev", later, 2)}
    expect_status("descendant review: landing", landing(rebased, review), 0,
                  "rev: counts", "issue patches identical (1)")
    expect_status("descendant review: landed", landed(review), 0, LANDED,
                  f"rev: on main: ran at {later}; counts for {rebased} on main")

    # The message changes while the declared CI inputs stay identical.
    amended = h.commit({"src/a": "issue\n"}, parent=main, message=f"fix{tag}: work, reworded")
    expect_status("amended: landing", landing(amended), 1, "rev: refused", amended,
                  "different message", "ci: counts")
    amended_main = h.merge(main, amended, f"chore{tag}: merge amended")
    h.git("branch", "-f", "main", amended_main)
    expect_status("amended: landed", landed(), 1, "check-landed: not landed: rev\n",
                  "ci: on main", NO_COUNTING, absent=(LANDED,))


def lean_cases(lean):
    """REQ-01, REQ-02: a landing that changes an extraction input runs the
    freshness test and fails while the committed extraction is stale."""
    h = lean.h
    tag = f"(jit:{ISSUE[:8]})"
    core, kernels = "crates/gf2-core/src/lib.rs", "crates/gf2-kernels-simd/src/lib.rs"
    runs = {"att": attested(3)}

    def landed(env=None):
        return lean.check(fixture(runs, ref=ISSUE), env={**ISSUE_ENV, **(env or {})})

    def land(path, regenerate, step):
        tip = lean.change(path, f"fix{tag}: change {step}", regenerate, parent=lean.base)
        merged = h.merge(lean.base, tip, f"chore{tag}: merge {step}")
        h.git("branch", "-f", "main", merged)
        return merged

    merged = land(core, False, "stale")
    expect("stale: no Lean file in the landing",
           "proofs" not in h.git("diff", "--name-only", f"{merged}^1", merged))
    expect_status("stale extraction", landed(), 1, "lean extraction: failed",
                  "Committed Lean extraction differs", core,
                  "check-landed: not landed: lean extraction\n", absent=(NONE_JUDGED,))
    os.remove(os.path.join(h.repo, LEAN_CHECK))
    expect_status("extraction script deleted from checkout", landed(), 1,
                  "lean extraction: failed", f"differs from {merged} at {LEAN_CHECK}",
                  absent=(NONE_JUDGED,))
    absent = h.commit({}, message=f"fix{tag}: remove extraction script")
    h.git("branch", "-f", "main", absent)
    expect_status("extraction script absent from landed revision", landed(), 0,
                  "lean extraction: no extraction", NONE_JUDGED)
    h.git("checkout", "-q", "--detach", merged)
    expect_status("landed revision without script, checkout with script", landed(), 0,
                  "lean extraction: no extraction", NONE_JUDGED)

    merged = land(core, True, "regenerated")
    expect_status("regenerated extraction", landed(), 0, NONE_JUDGED, "lean extraction: fresh",
                  f"passed at {merged}", core)
    expect_status("missing Lean tools", landed(env={"LEAN_TOOLS_DIR": h.store}), 1,
                  "lean extraction: failed", "scripts/install-lean-tools.sh", absent=(NONE_JUDGED,))
    h.git("checkout", "-q", "--detach", lean.base)
    expect_status("checkout differs from the landing", landed(), 1,
                  "lean extraction: failed", f"differs from {merged} at", absent=(NONE_JUDGED,))
    # Main moves on without touching an input: the landing is judged.
    later = h.commit({"other/x": "later\n"}, parent=merged, message="fix(jit:none): later")
    h.git("branch", "-f", "main", later)
    expect_status("main moved on", landed(), 0, NONE_JUDGED, f"passed at {merged}")

    # REQ-03: a path dependency the extraction script never names is an input.
    land(kernels, False, "dependency")
    expect_status("dependency input", landed(), 0, NONE_JUDGED, "lean extraction: fresh", kernels)

    # A landing outside every input runs no Lean tool.
    land("other/x", False, "unrelated")
    expect_status("unrelated change", landed(env={"LEAN_TOOLS_DIR": h.store}), 0, NONE_JUDGED,
                  "lean extraction: inputs unchanged")

    # A landing without a merge commit is judged from its oldest issue commit.
    first = lean.change(core, f"fix{tag}: change linear", parent=lean.base)
    second = lean.change("other/x", f"fix{tag}: change linear tail")
    h.git("branch", "-f", "main", second)
    expect("linear landing", h.git("rev-parse", f"{second}^1") == first)
    expect_status("linear stale extraction", landed(), 1, "lean extraction: failed",
                  "Committed Lean extraction differs", absent=(NONE_JUDGED,))

    # REQ-01, REQ-02: the issue's verify-lean verdict stands in for the check
    # only when it passed at a commit with the landing's inputs.
    no_tools = {"LEAN_TOOLS_DIR": h.store}
    tip = lean.change(core, f"fix{tag}: change proven", True, parent=lean.base)
    merged = h.merge(lean.base, tip, f"chore{tag}: merge proven")
    h.git("branch", "-f", "main", merged)

    def proven(run):
        return lean.check(fixture({"att": attested(3), "verify-lean": run}, ref=ISSUE),
                          env={**ISSUE_ENV, **no_tools})

    expect_status("verify-lean verdict reused", proven(executed("verify-lean", tip, 5)), 0,
                  LANDED, f"lean extraction: reused: verify-lean passed at {tip}",
                  f"inputs identical at {merged}")
    expect_status("verify-lean inputs differ", proven(executed("verify-lean", lean.base, 5)), 1,
                  "lean extraction: failed", f"verify-lean passed at {lean.base}",
                  f"differing inputs: {core}", "scripts/install-lean-tools.sh",
                  absent=(LANDED, "lean extraction: reused"))
    expect_lean_fallback(tip, merged, "not landed",
                         lambda runs, history: lean.check(fixture(runs, history, ref=ISSUE),
                                                          env=ISSUE_ENV))
    expect_status("issue without verify-lean", landed(env=no_tools), 1,
                  "lean extraction: failed", "no verify-lean gate",
                  absent=(NONE_JUDGED, "lean extraction: reused"))


def lean_batch_cases(lean, regenerate):
    h = lean.h
    core = "crates/gf2-core/src/lib.rs"
    first = lean.change(core, f"fix(jit:{ISSUE[:8]}): change extraction input", parent=lean.base)
    second = lean.change("other/x", f"fix(jit:{SOURCE_ISSUE[:8]}): unrelated", parent=lean.base)
    merged = h.merge(lean.base, first, f"chore(jit:{ISSUE[:8]}): merge first")
    tip = h.merge(merged, second, f"chore(jit:{SOURCE_ISSUE[:8]}): merge second")
    if regenerate:
        lean.regenerate()
        tip = h.commit({}, message="chore(jit:none): regenerate at integration tip")

    runs = {"ci": executed("ci", tip, 1)}
    status = 0 if regenerate else 1
    verdict = "lean extraction: fresh" if regenerate else "lean extraction: failed"
    detail = f"passed at {tip}" if regenerate else f"exited 1 at {tip}"
    issues = (ISSUE, SOURCE_ISSUE)
    calls = {}
    for issue_id in issues:
        calls.update(fixture(runs, issue_id=issue_id))
    for issue_id in issues:
        expect_status(f"batch before landing, {issue_id[:8]}, regenerated={regenerate}",
                      lean.check(calls, issue_id[:8], tip, script=CHECK_LANDING),
                      status, verdict, detail, core)
    h.git("checkout", "-q", "main")
    h.git("merge", "-q", "--ff-only", tip)
    if regenerate:
        # A later update leaves the original batch as the range to judge.
        h.commit({"other/x": "later\n"}, message="fix(jit:none): advance main")
    for issue_id in issues:
        expect_status(f"batch after landing, {issue_id[:8]}, regenerated={regenerate}",
                      lean.check(fixture(runs, ref=issue_id, issue_id=issue_id),
                                 env={"JIT_ISSUE_ID": issue_id}),
                      status, verdict, detail, core)
    if regenerate:
        branch_runs = {"ci": executed("ci", first, 1)}
        expect_status("regenerated batch, verdict recorded at the branch tip",
                      lean.check(fixture(branch_runs, ref=ISSUE), env=ISSUE_ENV),
                      0, "lean extraction: fresh", f"passed at {tip}", core)
        h.git("reflog", "expire", "--expire=all", "main")
        expect_status("regenerated batch without a main reflog entry",
                      lean.check(fixture(runs, ref=ISSUE), env=ISSUE_ENV),
                      0, "lean extraction: fresh", f"passed at {tip}", core)


def lean_stack_cases(lean, regenerate):
    """One `--no-ff` merge brings a linear stack in which each issue's newest
    commit has a later commit of another issue above it."""
    h = lean.h
    core, algebra = "crates/gf2-core/src/lib.rs", "crates/gf2-algebra/src/lib.rs"
    lean.change(core, f"fix(jit:{ISSUE[:8]}): change extraction input", parent=lean.base)
    lean.change(algebra, f"fix(jit:{SOURCE_ISSUE[:8]}): change another input")
    tip = lean.change("other/x", "fix(jit:none): finish the stack", regenerate)
    # Main has moved on, so the merge's tree and its first parent are its own.
    base = h.commit({"other/y": "y\n"}, parent=lean.base, message="fix(jit:none): advance main")
    h.git("checkout", "-q", "main")
    h.git("merge", "-q", "--ff-only", base)
    h.git("merge", "-q", "--no-ff", "-m", "chore(jit:none): merge stack", tip)
    merged = h.git("rev-parse", "HEAD")
    h.commit({"other/x": "later\n"}, message="fix(jit:none): later")

    def landed(issue_id, runs, env=None):
        return lean.check(fixture(runs, ref=issue_id, issue_id=issue_id),
                          env={"JIT_ISSUE_ID": issue_id, **(env or {})})

    def judge(reflog):
        for issue_id in (ISSUE, SOURCE_ISSUE):
            label = f"stack, {issue_id[:8]}, regenerated={regenerate}, {reflog}"
            result = landed(issue_id, {"ci": executed("ci", merged, 1)})
            if not regenerate:
                expect_status(label, result, 1, "lean extraction: failed",
                              f"exited 1 at {merged}", core, algebra, absent=(LANDED,))
                continue
            expect_status(label, result, 0, LANDED, "lean extraction: fresh",
                          f"passed at {merged}", core, algebra)
            expect_status(f"{label}, verify-lean verdict at the stack's tip",
                          landed(issue_id, {"verify-lean": executed("verify-lean", tip, 5)},
                                 {"LEAN_TOOLS_DIR": h.store}),
                          0, LANDED, f"lean extraction: reused: verify-lean passed at {tip}",
                          f"inputs identical at {merged}")

    judge("with a main reflog entry")
    h.git("reflog", "expire", "--expire=all", "main")
    judge("without a main reflog entry")


if __name__ == "__main__":
    raise SystemExit(main())
