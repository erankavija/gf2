#!/usr/bin/env python3
"""Behavioral test for scripts/check-landed.

A stand-in `jit` on PATH replays recorded `--json` output shaped like jit
1.0.0's; scratch git history lives under $TMPDIR. jit itself never runs.
"""

import os
import shutil
import tempfile

from landing_gates_fixture import (
    DEFINITIONS, ISSUE, Harness, attested, builtin, errored, executed, expect, expect_status,
    fixture, gates_toml, latest, not_run, report, reply, reused, run_id)
from landing_gates import RunStatus

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-landed")
CHECK_LANDING = os.path.join(os.path.dirname(SCRIPT), "check-landing")
LANDED = "check-landed: every executed run's verdict counts on main"
NO_COUNTING = "main reaches no commit for which its verdict counts"
NONE_JUDGED = "no executed-command gate, so no commit was judged"
ISSUE_ENV = {"JIT_ISSUE_ID": ISSUE}


def main():
    tmp = tempfile.mkdtemp(prefix="check-landed-test.", dir=os.environ.get("TMPDIR"))
    try:
        run_cases(Harness(tmp, SCRIPT))
        recreated_merge_cases(Harness(os.path.join(tmp, "recreated"), SCRIPT))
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


def recreated_merge_cases(h):
    """A branch merge recreated, same tree, on a reworded parent: the two
    checks agree on the verdicts recorded at the old merge."""
    os.makedirs(h.repo)
    h.git("init", "-q")
    short = ISSUE[:8]
    tag = f"(jit:{short})"
    base = h.commit({"src/a": "a\n", "other/x": "x\n"})
    work = h.commit({"src/a": "issue\n"}, message=f"fix{tag}: work")
    main_old = h.commit({"other/x": "main\n"}, parent=base, message="fix(jit:none): main")
    main_new = h.commit({"other/x": "main\n"}, parent=base,
                        message="fix(jit:none): main, reworded")

    def merge(ours, theirs, message=f"chore{tag}: merge main"):
        h.git("checkout", "-q", "--detach", ours)
        h.git("merge", "-q", "--no-ff", "-m", message, theirs)
        return h.git("rev-parse", "HEAD")

    old_tip = merge(work, main_old)
    new_tip = merge(work, main_new)
    expect("recreated merge", h.git("rev-parse", f"{old_tip}^{{tree}}")
           == h.git("rev-parse", f"{new_tip}^{{tree}}") and old_tip != new_tip)
    h.git("branch", "-f", "main", main_new)

    # The incident's shape: ci reuses the run at the old merge, rev ran there.
    runs = {"ci": reused("ci", run_id(10), 1), "rev": executed("rev", old_tip, 2),
            "att": attested(3), "val": builtin(4)}
    history = {"ci": [executed("ci", old_tip, 10)]}
    calls = {**fixture(runs, history), **fixture(runs, history, ref=ISSUE)}

    def landing(revision, calls=calls):
        return h.check(calls, short, revision, script=CHECK_LANDING)

    def landed(calls=calls):
        return h.check(calls, env=ISSUE_ENV)

    expect_status("recreated: landing", landing(new_tip), 0, "every required verdict counts",
                  "ci: counts", "declared inputs identical", "rev: counts",
                  "issue commits identical (1)")
    expect_status("recreated: before the merge", landed(), 1,
                  "check-landed: not landed: ci, rev\n",
                  f"commit {old_tip} of run {run_id(10)} is not on main", NO_COUNTING,
                  absent=(LANDED,))
    merged = merge(main_new, new_tip, f"chore{tag}: merge recreated tip")
    h.git("branch", "-f", "main", merged)
    expect_status("recreated: after the merge", landed(), 0, LANDED,
                  f"ci: on main: ran at {old_tip} via origin run {run_id(10)};"
                  f" counts for {merged} on main: declared inputs identical",
                  f"rev: on main: ran at {old_tip}; counts for {merged} on main:"
                  " issue commits identical (1)")

    # A gate without declared inputs counts only for its commit: both refuse.
    plain = dict(runs, plain=executed("plain", old_tip, 5))
    plain_calls = {**fixture(plain, history), **fixture(plain, history, ref=ISSUE)}
    expect_status("recreated: no inputs, landing", landing(new_tip, plain_calls), 1,
                  "plain: refused", "no declared inputs")
    expect_status("recreated: no inputs, landed", landed(plain_calls), 1,
                  "check-landed: not landed: plain\n", NO_COUNTING, absent=(LANDED,))

    # A review recorded at a descendant of the landed tip counts for that tip,
    # a merge base of the two.
    later = h.commit({"other/y": "y\n"}, parent=new_tip, message="fix(jit:none): later")
    h.git("branch", "-f", "main", new_tip)
    review = {"rev": executed("rev", later, 2)}
    review_calls = {**fixture(review), **fixture(review, ref=ISSUE)}
    expect_status("descendant review: landing", landing(new_tip, review_calls), 0,
                  "rev: counts", "issue commits identical (1)")
    expect_status("descendant review: landed", landed(review_calls), 0, LANDED,
                  f"rev: on main: ran at {later}; counts for {new_tip} on main")

    # An amended commit of the issue lands instead: the review counts for
    # neither check, while ci's inputs are still identical on main.
    amended = h.commit({"src/a": "issue\n"}, parent=base, message=f"fix{tag}: work, reworded")
    amended_main = merge(main_new, amended, f"chore{tag}: merge amended")
    h.git("branch", "-f", "main", amended_main)
    expect_status("amended: landing", landing(amended_main), 1, "rev: refused",
                  f"issue commits differ: added {amended}", "ci: counts")
    expect_status("amended: landed", landed(), 1, "check-landed: not landed: rev\n",
                  "ci: on main", NO_COUNTING, absent=(LANDED,))


if __name__ == "__main__":
    raise SystemExit(main())
