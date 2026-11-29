#!/usr/bin/env python3
"""Behavioral test for scripts/check-landing.

A stand-in `jit` on PATH replays recorded `--json` output shaped like jit
1.0.0's; scratch git history lives under $TMPDIR. jit itself never runs.
"""

import os
import shutil
import subprocess
import sys
import tempfile

from landing_gates_fixture import (
    DEFINITIONS, ISSUE, Harness, attested, builtin, errored, executed, expect_status, fixture,
    gates_toml, latest, not_run, report, reply, reused, run_id)
from landing_gates import RunStatus

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-landing")
SUCCESS = "every required verdict counts"


def main():
    tmp = tempfile.mkdtemp(prefix="check-landing-test.", dir=os.environ.get("TMPDIR"))
    try:
        run_cases(Harness(tmp, SCRIPT))
        review_cases(Harness(os.path.join(tmp, "review"), SCRIPT))
    finally:
        shutil.rmtree(tmp)
    return report("check-landing")


def run_cases(h):
    os.makedirs(h.repo)
    h.git("init", "-q")
    base = h.commit({"src/a": "a\n", "src/d/skip1.md": "s\n", "other/x": "x\n"})
    # Changes inside declared exclusions only: a glob and a directory match.
    excluded = h.commit({"src/d/skip1.md": "t\n", "src/d/target/out": "o\n"})
    in_root = h.commit({"src/a": "b\n"})
    outside = h.commit({"other/x": "y\n"}, parent=base)
    h.git("branch", "tip", excluded)
    h.git("checkout", "-q", "--detach", base)
    h.git("commit", "-q", "--allow-empty", "-m", "same tree")
    same_tree = h.git("rev-parse", "HEAD")
    absent = "f" * 40
    short = ISSUE[:8]

    all_kinds = {"ci": executed("ci", base, 1), "plain": executed("plain", base, 2),
                 "att": attested(3), "val": builtin(4)}

    # REQ-01, REQ-04: exact commit; manual and built-in gates by status alone.
    result = h.check(fixture(all_kinds), short, base)
    expect_status("exact commit", result, 0, SUCCESS, "att: attested",
                  "val: store-judged", "ci: counts", "plain: counts")

    # The landed gate judges the merge after this check: skipped, never queried.
    result = h.check(fixture(dict(all_kinds, landed=not_run("landed"))), short, base)
    expect_status("landed skipped", result, 0, SUCCESS,
                  "  landed: judged after the merge\n")

    # REQ-01, REQ-06: a change inside a declared exclusion keeps the verdict.
    runs = dict(all_kinds, plain=executed("plain", excluded, 2))
    result = h.check(fixture(runs), short, "tip")
    expect_status("exclusion change", result, 0, SUCCESS,
                  f"ran at {base}", "declared inputs identical")

    # REQ-02, REQ-06: a change inside an input root refuses, naming the path.
    runs = dict(all_kinds, plain=executed("plain", in_root, 2))
    result = h.check(fixture(runs), short, in_root)
    expect_status("input root change", result, 1, "ci: refused",
                  f"recorded commit {base}", f"expected {in_root}", "src/a",
                  absent=(SUCCESS, "skip1.md", "target/out"))

    # REQ-02, REQ-06: a gate without declared inputs counts for its commit only.
    runs = dict(all_kinds, ci=executed("ci", outside, 1))
    result = h.check(fixture(runs), short, outside)
    expect_status("no declared inputs", result, 1, "plain: refused",
                  f"recorded commit {base}", f"expected {outside}",
                  "no declared inputs", "other/x", absent=(SUCCESS,))

    # Without declared inputs an identical tree at another commit still refuses.
    runs = dict(all_kinds, ci=executed("ci", same_tree, 1))
    result = h.check(fixture(runs), short, same_tree)
    expect_status("no inputs, same tree", result, 1, "plain: refused",
                  f"recorded commit {base}", "no declared inputs", absent=(SUCCESS,))

    # REQ-02: an executed run that records no commit.
    runs = dict(all_kinds, ci=executed("ci", None, 1))
    result = h.check(fixture(runs), short, base)
    expect_status("no commit", result, 1, "ci: refused", "recorded commit none",
                  f"expected {base}", absent=(SUCCESS,))

    # REQ-02: a recorded commit unknown to this repository.
    runs = dict(all_kinds, ci=executed("ci", absent, 1))
    result = h.check(fixture(runs), short, base)
    expect_status("unknown commit", result, 1, "ci: refused",
                  f"recorded commit {absent}", "not in this repository",
                  absent=(SUCCESS,))

    # REQ-02: a run that did not pass names its commits and input paths.
    runs = dict(all_kinds, ci=executed("ci", base, 1, RunStatus.FAILED),
                plain=executed("plain", in_root, 2))
    result = h.check(fixture(runs), short, in_root)
    expect_status("failed at older commit", result, 1, "ci: refused",
                  f"recorded commit {base}", f"expected {in_root}",
                  "differing input paths: src/a", f"latest run {run_id(1)} is failed",
                  absent=(SUCCESS, "skip1.md"))
    result = h.check(fixture(dict(all_kinds, ci=executed("ci", base, 1, RunStatus.FAILED))),
                     short, base)
    expect_status("failed at expected commit", result, 1, "ci: refused",
                  f"recorded commit {base}", f"expected {base}",
                  "differing input paths: none", f"latest run {run_id(1)} is failed",
                  absent=(SUCCESS,))
    result = h.check(fixture(dict(all_kinds, ci=errored("ci", base, 1))), short, base)
    expect_status("latest error", result, 1, "ci: refused",
                  f"latest run {run_id(1)} is error", absent=(SUCCESS,))
    for key, run in (("att", attested(3, RunStatus.FAILED)), ("val", builtin(4, RunStatus.FAILED))):
        result = h.check(fixture(dict(all_kinds, **{key: run})), short, base)
        expect_status(f"{key} failed", result, 1, f"{key}: refused", "is failed",
                      "no commit applies", absent=(SUCCESS,))
    result = h.check(fixture(dict(all_kinds, att=not_run("att"))), short, base)
    expect_status("manual never run", result, 1, "att: refused", "has no run",
                  "no commit applies", absent=(SUCCESS,))
    # A run whose record another machine wrote is listed without its record.
    absent_record = not_run("ci", run_id(1), RunStatus.PASSED)
    for label, ci in (("executed never run", not_run("ci")), ("record absent", absent_record)):
        result = h.check(fixture(dict(all_kinds, ci=ci)), short, base)
        expect_status(label, result, 1, "ci: refused", "has no run",
                      "recorded commit none", f"expected {base}",
                      "differing input paths", absent=(SUCCESS,))
    # A gate that records no commit is judged by the status jit lists for it,
    # with or without its run record on this machine.
    for label, key, entry, detail in (
            ("manual record absent", "att", not_run("att", run_id(3), RunStatus.PASSED),
             f"att: attested: run {run_id(3)} passed; its record is not on this machine"),
            ("manual passed, no run id", "att", not_run("att", status=RunStatus.PASSED),
             "att: attested: passed; its record is not on this machine"),
            ("built-in record absent", "val", not_run("val", run_id(4), RunStatus.PASSED),
             f"val: store-judged: run {run_id(4)} passed; its record is not on this machine")):
        result = h.check(fixture(dict(all_kinds, **{key: entry})), short, base)
        expect_status(label, result, 0, SUCCESS, detail)
    result = h.check(fixture(dict(all_kinds, val=not_run("val", run_id(4), RunStatus.FAILED))),
                     short, base)
    expect_status("built-in failed, record absent", result, 1, "val: refused",
                  f"latest run {run_id(4)} is failed", absent=(SUCCESS,))
    # jit lists a gate the issue does not require as pending: never passed.
    unrequired = fixture(all_kinds)
    unrequired[f"gate status {ISSUE} att --json"] = latest(not_run("att"))
    result = h.check(unrequired, short, base)
    expect_status("unrequired gate", result, 1, "att: refused", "has no run",
                  "no commit applies", absent=(SUCCESS,))
    # jit lists an entry for every gate, so an empty list is an error.
    result = h.check(fixture(dict(all_kinds, ci=None)), short, base)
    expect_status("no entry listed", result, 2, "listed no entry for the gate",
                  absent=(SUCCESS,))

    # REQ-03: a reused verdict is judged by the run that executed the checker.
    source = executed("ci", base, 10)
    history = {"ci": [reused("ci", run_id(10), 11), source, errored("ci", outside, 12)]}
    runs = dict(all_kinds, ci=reused("ci", run_id(10), 5),
                plain=executed("plain", excluded, 2))
    result = h.check(fixture(runs, history), short, excluded)
    expect_status("historical error then passing source", result, 0, SUCCESS, f"ran at {base}",
                  f"via origin run {run_id(10)}")
    history = {"ci": [reused("ci", run_id(10), 11), source]}
    runs["plain"] = executed("plain", in_root, 2)
    result = h.check(fixture(runs, history), short, in_root)
    expect_status("reused refused", result, 1, "ci: refused",
                  f"recorded commit {base}", f"expected {in_root}", "src/a",
                  "needs a forced evaluation at", "--force", absent=(SUCCESS,))
    # A failed reused run names its origin run and the input paths.
    failed_runs = dict(runs, ci=reused("ci", run_id(10), 5, RunStatus.FAILED))
    result = h.check(fixture(failed_runs, history), short, in_root)
    expect_status("reused failed", result, 1, "ci: refused",
                  f"recorded commit {base} via origin run {run_id(10)}",
                  f"expected {in_root}", "differing input paths: src/a",
                  f"latest run {run_id(5)} is failed", "needs a forced evaluation at",
                  absent=(SUCCESS,))
    for label, origin in (("reused origin error", errored("ci", base, 10)),
                          ("reused origin failed", executed("ci", base, 10, RunStatus.FAILED))):
        bad_origin_history = {"ci": [origin]}
        result = h.check(fixture(dict(all_kinds, ci=reused("ci", run_id(10), 5)),
                                 bad_origin_history), short, base)
        expect_status(label, result, 1, "ci: refused",
                      f"recorded commit {base} via origin run {run_id(10)}",
                      f"expected {base}", "differing input paths: none",
                      f"origin run {run_id(10)} is {origin['status']}",
                      "needs a forced evaluation at", "--force", absent=(SUCCESS,))
    missing = {"ci": [executed("ci", base, 12)]}
    result = h.check(fixture(runs, missing), short, in_root)
    expect_status("reused source missing", result, 1, "ci: refused",
                  "needs a forced evaluation at", absent=(SUCCESS,))

    # REQ-05: jit unavailable, the issue missing, jit failing.
    result = h.check(fixture(all_kinds), short, base, jit_on_path=False)
    expect_status("jit unavailable", result, 2, "cannot run jit", absent=(SUCCESS,))
    not_found = {f"issue show {short} --json": reply(
        {"error": {"code": "ISSUE_NOT_FOUND", "message": f"Issue not found: {short}",
                   "details": {"issue_id": short}}}, rc=3)}
    result = h.check(not_found, short, base)
    expect_status("issue not found", result, 2, "issue not found", absent=(SUCCESS,))
    broken = fixture(all_kinds)
    broken[f"gate status {ISSUE} val --json"] = {"out": "not json\n", "rc": 0}
    result = h.check(broken, short, base)
    expect_status("jit garbage", result, 2, "no JSON object", absent=(SUCCESS,))
    # The superseded single-object reply is refused at the jit boundary.
    single = fixture(all_kinds)
    single[f"gate status {ISSUE} ci --json"] = reply(executed("ci", base, 1))
    result = h.check(single, short, base)
    expect_status("single-object reply", result, 2, "printed no results list",
                  absent=(SUCCESS,))

    # Gate definitions come from the store's gates.toml.
    h.write_gates("[[gates]\n")
    result = h.check(fixture(all_kinds), short, base)
    expect_status("malformed registry", result, 2, "not valid TOML", absent=(SUCCESS,))
    h.write_gates(gates_toml({k: v for k, v in DEFINITIONS.items() if k != "val"}))
    result = h.check(fixture(all_kinds), short, base)
    expect_status("gate not in registry", result, 2, "defines no gate 'val'", absent=(SUCCESS,))
    h.write_gates(gates_toml(DEFINITIONS))
    no_store = {"JIT_DATA_DIR": os.path.join(h.store, "absent")}
    result = h.check(fixture(all_kinds), short, base, env=no_store)
    expect_status("store missing", result, 2,
                  "cannot read", absent=(SUCCESS,))
    result = h.check({}, short, base)
    expect_status("jit fails", result, 2, "exited 97", absent=(SUCCESS,))

    unknown_status = fixture(all_kinds)
    unknown_status[f"gate status {ISSUE} ci --json"] = latest(
        {**executed("ci", base, 1), "status": "mystery-status"}
    )
    result = h.check(unknown_status, short, base)
    expect_status("unknown run status", result, 2,
                  "unknown gate run status 'mystery-status'", absent=(SUCCESS,))

    # Usage and revision errors.
    expect_status("no arguments", h.check({}), 64, "usage", absent=(SUCCESS,))
    expect_status("bad revision", h.check(fixture(all_kinds), short, "no-such-rev"),
                  64, "cannot resolve revision", absent=(SUCCESS,))


def review_cases(h):
    """A verdict declared to follow the issue's commits (`reserved.counts_by`)."""
    os.makedirs(h.repo)
    h.git("init", "-q")
    short = ISSUE[:8]
    tag = f"fix(jit:{short}): "
    base = h.commit({"src/a": "a\n", "other/x": "x\n", "other/y": "y\n"})
    reviewed = h.commit({"src/a": "issue\n"}, message=tag + "one")
    main1 = h.commit({"other/x": "main\n"}, parent=base)
    main2 = h.commit({"src/a": "main\n"}, parent=main1)

    def merged(ours, theirs, resolution=None):
        h.git("checkout", "-q", "--detach", ours)
        try:
            h.git("merge", "-q", "--no-ff", "-m", f"chore(jit:{short}): merge main", theirs)
        except subprocess.CalledProcessError:
            if resolution is None:
                raise
            for path, text in resolution.items():
                with open(os.path.join(h.repo, path), "w") as f:
                    f.write(text)
            h.git("add", "-A")
            h.git("commit", "-q", "-m", f"chore(jit:{short}): merge main")
        return h.git("rev-parse", "HEAD")

    def check(recorded, revision):
        return h.check(fixture({"rev": executed("rev", recorded, 1)}), short, revision)

    # Merging other work in keeps the review.
    clean = merged(reviewed, main1)
    expect_status("review: merge of main", check(reviewed, clean), 0, SUCCESS,
                  f"ran at {reviewed}", "issue commits identical (1)")

    # A merge recreated with the same tree on a reworded parent keeps it.
    reworded = h.commit({"other/x": "main\n"}, parent=base, message="reworded")
    recreated = merged(reviewed, reworded)
    expect_status("review: recreated merge", check(clean, recreated), 0, SUCCESS,
                  f"ran at {clean}", "issue commits identical (1)")

    # A new commit of the issue ends it and is named.
    added = h.commit({"src/b": "more\n"}, parent=clean, message=tag + "two")
    expect_status("review: new issue commit", check(reviewed, added), 1, "rev: refused",
                  f"issue commits differ: added {added}", absent=(SUCCESS,))

    # An amended commit of the issue is another commit.
    amended = h.commit({"src/a": "issue\n"}, parent=base, message=tag + "one, reworded")
    expect_status("review: amended issue commit", check(reviewed, amended), 1,
                  "rev: refused", f"added {amended}", f"absent {reviewed}",
                  absent=(SUCCESS,))

    # A merge that resolves a file of the issue by hand ends it and is named.
    by_hand = merged(reviewed, main2, {"src/a": "resolved\n"})
    expect_status("review: manual resolution", check(reviewed, by_hand), 1,
                  "rev: refused", f"merge {by_hand} resolves src/a by hand",
                  absent=(SUCCESS,))

    # A commit of other work between review and revision changes nothing.
    other = h.commit({"other/y": "z\n"}, parent=clean, message="fix(jit:none): other")
    expect_status("review: unrelated commit", check(reviewed, other), 0, SUCCESS,
                  "issue commits identical (1)")

    # A review at a commit without work of the issue counts for that commit only.
    expect_status("review: no issue commit", check(base, main1), 1, "rev: refused",
                  "holds no commit of", absent=(SUCCESS,))
    expect_status("review: exact commit", check(base, base), 0, SUCCESS)


if __name__ == "__main__":
    sys.exit(main())
