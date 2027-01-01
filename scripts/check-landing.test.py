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
    DEFINITIONS, ISSUE, SOURCE_ISSUE, Harness, LeanRepository, attested, builtin, errored, executed, expect,
    expect_lean_fallback, expect_status, fixture, manifest,
    gates_toml, latest, not_run, report, reply, reused, run_id)
from landing_gates import GitError, LEAN_CHECK, RunStatus, require_git_version

SCRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-landing")
SWEEP = os.path.join(os.path.dirname(SCRIPT), "sweep-verdict-pins")
SUCCESS = "every required verdict counts"


def main():
    try:
        require_git_version()
    except GitError as err:
        sys.exit(f"check-landing self-test: {err}")
    tmp = tempfile.mkdtemp(prefix="check-landing-test.", dir=os.environ.get("TMPDIR"))
    try:
        run_cases(Harness(tmp, SCRIPT))
        review_cases(Harness(os.path.join(tmp, "review"), SCRIPT))
        pin_cases(Harness(os.path.join(tmp, "pins"), SCRIPT))
        quoted_path_cases(Harness(os.path.join(tmp, "quoted"), SCRIPT))
        worktree_cases(Harness(os.path.join(tmp, "worktree"), SCRIPT))
        lean = os.path.join(tmp, "lean")
        lean_cases(LeanRepository(Harness(lean, SCRIPT), lean))
    finally:
        shutil.rmtree(tmp)
    return report("check-landing")


def run_cases(h):
    os.makedirs(h.repo)
    h.git("init", "-q", "--initial-branch=main")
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

    # A difference in Rust line comments alone keeps the verdict; code, a
    # string that holds `//`, another file type or an added file does not.
    rust = h.commit({"src/k.rs": "// a\nfn k() {}\n", "src/n.txt": "// a\n"}, parent=base)
    comments = h.commit({"src/k.rs": "/// b\n\n// c\nfn k() {}\n"}, parent=rust)
    code = h.commit({"src/k.rs": "// a\nfn k() { }\n"}, parent=rust)
    text = h.commit({"src/n.txt": "// b\n"}, parent=rust)
    added = h.commit({"src/new.rs": "// only a comment\n"}, parent=rust)
    runs = dict(all_kinds, ci=executed("ci", rust, 1), plain=executed("plain", comments, 2))
    result = h.check(fixture(runs), short, comments)
    expect_status("comment-only change", result, 0, SUCCESS,
                  f"ran at {rust}", "declared inputs identical")
    for label, tip, path in (("code change beside comments", code, "src/k.rs"),
                             ("comment marker in another file type", text, "src/n.txt"),
                             ("added comment-only file", added, "src/new.rs")):
        runs = dict(all_kinds, ci=executed("ci", rust, 1), plain=executed("plain", tip, 2))
        result = h.check(fixture(runs), short, tip)
        expect_status(label, result, 1, "ci: refused", path, absent=(SUCCESS,))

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

    ci = DEFINITIONS["ci"]
    for label, definition, message in (
        ("unknown gate mode", {**ci, "mode": "mystery-mode"},
         "unknown gate mode 'mystery-mode'"),
        ("unknown checker type", {**ci, "checker": {**ci["checker"], "type": "mystery-checker"}},
         "unknown checker type 'mystery-checker'"),
    ):
        h.write_gates(gates_toml({**DEFINITIONS, "ci": definition}))
        result = h.check(fixture(all_kinds), short, base)
        expect_status(label, result, 2, message, absent=(SUCCESS,))
    h.write_gates(gates_toml(DEFINITIONS))

    unknown_derivation = fixture(all_kinds)
    ci_run = executed("ci", base, 1)
    unknown_derivation[f"gate status {ISSUE} ci --json"] = latest(
        {**ci_run, "origin": {**ci_run["origin"], "derivation": "mystery-derivation"}}
    )
    result = h.check(unknown_derivation, short, base)
    expect_status("unknown run derivation", result, 2,
                  "unknown run derivation 'mystery-derivation'", absent=(SUCCESS,))

    # Usage and revision errors.
    expect_status("no arguments", h.check({}), 64, "usage", absent=(SUCCESS,))
    expect_status("bad revision", h.check(fixture(all_kinds), short, "no-such-rev"),
                  64, "cannot resolve revision", absent=(SUCCESS,))


def review_cases(h):
    os.makedirs(h.repo)
    h.git("init", "-q", "--initial-branch=main")
    short = ISSUE[:8]
    tag = f"fix(jit:{short}): "
    merge_message = f"chore(jit:{short}): merge issue"
    base = h.commit({"src/a": "old\nkeep\nnear\n", "src/b": "head\ntail\n"})
    first = h.commit({"src/a": "issue\nkeep\nnear\n"}, parent=base,
                     message=tag + "one\n\nReview message body.")
    reviewed = h.commit({"src/b": "head\nissue\ntail\n"}, message=tag + "two")
    main = h.commit({"src/a": "old\nkeep\nmain\n"}, parent=base)
    h.git("branch", "-f", "main", main)

    def check(recorded, revision):
        return h.check(fixture({"rev": executed("rev", recorded, 1)}), short, revision)

    h.git("checkout", "-q", "--detach", reviewed)
    h.git("rebase", "main")
    clean = h.git("rev-parse", "HEAD")
    expect("clean rebase rewrites commits", clean != reviewed)
    expect_status("review: clean rebase", check(reviewed, clean), 0, SUCCESS,
                  f"ran at {reviewed}", "issue patches identical (2)")

    changed = h.commit({"src/b": "head\naltered\ntail\n"}, parent=f"{clean}^",
                       message=tag + "two")
    expect_status("review: altered rebased patch", check(reviewed, changed), 1,
                  "rev: refused", changed, absent=(SUCCESS,))
    added = h.commit({"src/c": "more\n"}, parent=clean, message=tag + "three")
    expect_status("review: new issue commit", check(reviewed, added), 1,
                  "rev: refused", absent=(SUCCESS,))
    expect_status("review: dropped issue commit", check(reviewed, f"{clean}^"), 1,
                  "rev: refused", absent=(SUCCESS,))
    # An ancestor verdict can cover new work only for an opted-in gate.
    expect_status("review: direct descendant without opt-in", check(clean, added), 1,
                  "rev: refused", absent=(SUCCESS,))
    policy = dict(DEFINITIONS["rev"]["reserved"], counts_for_descendants=True)
    h.write_gates(gates_toml(dict(DEFINITIONS, rev=dict(DEFINITIONS["rev"], reserved=policy))))
    expect_status("review: direct descendant", check(clean, added), 0, SUCCESS,
                  f"ran at {clean}", "reviewed commit is an ancestor")
    expect_status("review: diverged patch", check(reviewed, changed), 1,
                  "rev: refused", absent=(SUCCESS,))
    expect_status("review: clean rebase with descendant opt-in", check(reviewed, clean), 0,
                  SUCCESS, "issue patches identical (2)")
    failed = fixture({"rev": executed("rev", clean, 1, RunStatus.FAILED)})
    expect_status("review: failed at ancestor", h.check(failed, short, added), 1,
                  "rev: refused", absent=(SUCCESS,))
    h.write_gates(gates_toml(DEFINITIONS))
    reworded = h.commit({"src/b": "head\nissue\ntail\n"}, parent=f"{clean}^",
                        message=tag + "two\n\nExtra message body.")
    expect_status("review: amended message body", check(reviewed, reworded), 1,
                  "rev: refused", reworded, absent=(SUCCESS,))

    h.git("checkout", "-q", "--detach", main)
    h.git("cherry-pick", reviewed, first)
    reordered = h.git("rev-parse", "HEAD")
    expect_status("review: reordered issue commits", check(reviewed, reordered), 1,
                  "rev: refused", absent=(SUCCESS,))

    catch_up = h.merge(reviewed, main, f"chore(jit:{short}): merge main")
    expect_status("review: refuse catch-up merge", check(reviewed, catch_up), 1,
                  catch_up, "merge of main", absent=(SUCCESS,))
    integration = h.merge(main, clean, merge_message)
    carried = h.merge(main, catch_up, merge_message)
    expect_status("review: refuse a merge of main carried by an integrated branch",
                  check(reviewed, carried), 1, catch_up, "merge of main", absent=(SUCCESS,))
    expect_status("review: batch integration", check(reviewed, integration), 0, SUCCESS,
                  "issue patches identical (2)")
    appended = h.commit({"src/b": "head\ntail\nend\n"}, parent=main)
    two_sided = h.merge(integration, appended, merge_message)
    expect("clean two-sided merge of an issue file",
           h.git("show", f"{two_sided}:src/b") == "head\nissue\ntail\nend", two_sided)
    expect_status("review: clean batch merge editing an issue file on both sides",
                  check(reviewed, two_sided), 0, SUCCESS, "issue patches identical (2)")
    other = h.commit({"src/z": "other\n"}, parent=main)
    h.git("checkout", "-q", "--detach", integration)
    h.git("merge", "-q", "--no-ff", "--no-commit", other)
    with open(os.path.join(h.repo, "src/b"), "w") as f:
        f.write("head\nissue\nedited\ntail\n")
    h.git("add", "-A")
    h.git("commit", "-q", "-m", merge_message)
    hand_edit = h.git("rev-parse", "HEAD")
    expect_status("review: batch merge with a hand edit and no conflict",
                  check(reviewed, hand_edit), 1, "rev: refused",
                  f"merge {hand_edit} resolves src/b by hand", absent=(SUCCESS,))
    side = h.commit({"src/b": "head\nside\ntail\n"}, parent=main)
    resolved_batch = h.merge(integration, side, merge_message,
                             {"src/b": "head\nside\nissue\ntail\n"})
    expect_status("review: batch conflict resolved by hand", check(reviewed, resolved_batch), 1,
                  "rev: refused", f"merge {resolved_batch} resolves src/b by hand",
                  absent=(SUCCESS,))

    h.git("branch", "-f", "main", side)
    h.git("checkout", "-q", "--detach", reviewed)
    try:
        h.git("rebase", "main")
    except subprocess.CalledProcessError:
        preserved_lines = "head\nside\nissue\ntail\n"
        with open(os.path.join(h.repo, "src/b"), "w") as f:
            f.write(preserved_lines)
        h.git("add", "src/b")
        h.git("-c", "core.editor=/bin/true", "rebase", "--continue")
    else:
        raise AssertionError("expected a rebase conflict")
    resolved = h.git("rev-parse", "HEAD")
    for sha in reviewed, resolved:
        diff = h.git("diff", "--unified=0", f"{sha}^", sha, "--", "src/b")
        expect("resolution preserves changed lines",
               [line for line in diff.splitlines()[4:] if line[:1] in "+-"] == ["+issue"],
               diff)
    expect_status("review: hand-resolved rebase with identical changed lines",
                  check(reviewed, resolved), 1, "rev: refused", "conflict", absent=(SUCCESS,))

    expect_status("review: a reviewed commit without issue commits counts only for itself",
                  check(base, main), 1, "rev: refused", "counts only for that commit",
                  absent=(SUCCESS,))
    expect_status("review: exact commit", check(base, base), 0, SUCCESS)


def pin_cases(h):
    os.makedirs(h.repo)
    h.git("init", "-q", "--initial-branch=main")
    short = ISSUE[:8]
    base = h.commit({"src/a": "base\n", "other/x": "base\n"})
    old = h.commit({"src/a": "issue\n"}, parent=base)
    unpinned = h.commit({"other/x": "prior input-counted tip\n"}, parent=old)
    calls = fixture({"ci": executed("ci", old, 1)})
    expect_status("pin a run made outside tracker-env", h.check(calls, short, old), 0, SUCCESS)
    pin = f"refs/jit/pinned/{short}/{old}"
    expect("recorded commit pinned", h.git("for-each-ref", "--format=%(objectname)", pin) == old)

    main = h.commit({"other/x": "main\n"}, parent=base)
    h.git("branch", "-f", "main", main)
    h.git("checkout", "-q", "--detach", old)
    h.git("rebase", "main")
    rebased = h.git("rev-parse", "HEAD")
    h.git("reflog", "expire", "--expire=now", "--all")
    h.git("gc", "--prune=now")
    expect_status("pinned input verdict after rebase and gc", h.check(calls, short, rebased),
                  0, SUCCESS, "declared inputs identical")
    missing = fixture({"ci": executed("ci", unpinned, 2)})
    expect_status("unresolvable input verdict after rewrite and gc",
                  h.check(missing, short, rebased), 1, f"recorded commit {unpinned}",
                  "recorded commit is not in this repository", absent=(SUCCESS,))

    merged = h.merge(main, rebased, f"chore(jit:{short}): merge issue")
    h.git("branch", "-f", "main", merged)
    open_calls = fixture({"landed": builtin(3), "evidence": not_run("evidence")},
                         state="gated")
    rejected = f"refs/jit/pinned/{SOURCE_ISSUE[:8]}/{base}"
    missing_id = "00000000"
    unknown = f"refs/jit/pinned/{missing_id}/{base}"
    for ref in rejected, unknown:
        h.git("update-ref", ref, base)
    open_calls[f"issue show {SOURCE_ISSUE[:8]} --json"] = reply(
        {"id": SOURCE_ISSUE, "state": "rejected"})
    open_calls[f"issue show {missing_id} --json"] = reply(
        {"error": {"code": "ISSUE_NOT_FOUND", "message": f"Issue not found: {missing_id}"}},
        rc=3)
    expect_status("sweep after landing with pending evidence", h.check(open_calls, script=SWEEP),
                  0, missing_id)
    refs = h.git("for-each-ref", "--format=%(refname)", "refs/jit/pinned").splitlines()
    expect("sweep preserves open and unknown issue pins", set(refs) == {pin, unknown}, refs)

    done_calls = fixture({"ci": executed("ci", old, 1)}, state="done")
    done_calls[f"issue show {missing_id} --json"] = open_calls[f"issue show {missing_id} --json"]
    expect_status("check-landing also sweeps", h.check(done_calls, short, rebased), 0, SUCCESS)
    refs = h.git("for-each-ref", "--format=%(refname)", "refs/jit/pinned").splitlines()
    expect("sweep removes done issue pins", refs == [unknown], refs)



def quoted_path_cases(h):
    """An issue file whose name git quotes (non-ASCII) is still judged."""
    os.makedirs(h.repo)
    h.git("init", "-q", "--initial-branch=main")
    short = ISSUE[:8]
    merge_message = f"chore(jit:{short}): merge issue"
    base = h.commit({"src/\u00e4": "head\ntail\n"})
    reviewed = h.commit({"src/\u00e4": "head\nissue\ntail\n"}, parent=base,
                        message=f"fix(jit:{short}): quoted name")
    main = h.commit({"src/z": "main\n"}, parent=base)
    h.git("branch", "-f", "main", main)
    integration = h.merge(main, reviewed, merge_message)
    other = h.commit({"src/y": "other\n"}, parent=main)
    h.git("checkout", "-q", "--detach", integration)
    h.git("merge", "-q", "--no-ff", "--no-commit", other)
    with open(os.path.join(h.repo, "src/\u00e4"), "w") as f:
        f.write("head\nissue\nedited\ntail\n")
    h.git("add", "-A")
    h.git("commit", "-q", "-m", merge_message)
    hand_edit = h.git("rev-parse", "HEAD")
    calls = fixture({"rev": executed("rev", reviewed, 1)})
    expect_status("review: hand edit in an issue file with a quoted name",
                  h.check(calls, short, hand_edit), 1, "rev: refused",
                  f"merge {hand_edit} resolves src/\u00e4 by hand", absent=(SUCCESS,))


def worktree_cases(h):
    """A linked worktree without JIT_DATA_DIR is refused, naming the entry point."""
    os.makedirs(h.repo)
    h.git("init", "-q", "--initial-branch=main")
    base = h.commit({"src/a": "a\n"})
    linked = os.path.join(os.path.dirname(h.repo), "linked")
    h.git("worktree", "add", "-q", "--detach", linked, base)
    env = {**h.env, "PATH": h.bin}
    proc = subprocess.run([sys.executable, "-B", SCRIPT, ISSUE[:8], base], cwd=linked,
                          env=env, capture_output=True, text=True)
    expect_status("worktree: bare run is refused", (proc.returncode, proc.stdout, proc.stderr),
                  2, "scripts/tracker-env", absent=(SUCCESS, "cannot read"))
    h.check(fixture({}), ISSUE[:8], base)  # writes the stand-in's replies
    proc = subprocess.run([sys.executable, "-B", SCRIPT, ISSUE[:8], base], cwd=linked,
                          env={**env, "JIT_DATA_DIR": h.store}, capture_output=True, text=True)
    expect_status("worktree: JIT_DATA_DIR names the store",
                  (proc.returncode, proc.stdout, proc.stderr), 0, SUCCESS)


def lean_cases(lean):
    """REQ-01, REQ-02: a candidate that changes an extraction input is refused
    before the merge while the committed extraction is stale."""
    h = lean.h
    short = ISSUE[:8]
    core = "crates/gf2-core/src/lib.rs"
    calls = fixture({"att": attested(3)})

    stale = lean.change(core, f"fix(jit:{short}): stale", parent=lean.base)
    expect_status("stale extraction", lean.check(calls, short, stale), 1,
                  "lean extraction: failed", "Committed Lean extraction differs", core,
                  "check-landing: refused: the lean extraction failed", absent=(SUCCESS,))
    os.remove(os.path.join(h.repo, LEAN_CHECK))
    expect_status("extraction script deleted from checkout", lean.check(calls, short, stale), 1,
                  "lean extraction: failed", f"differs from {stale} at {LEAN_CHECK}",
                  absent=(SUCCESS,))
    absent = h.commit({}, message=f"fix(jit:{short}): remove extraction script")
    expect_status("extraction script absent from revision", lean.check(calls, short, absent), 0,
                  "lean extraction: no extraction", SUCCESS)
    fresh = lean.change(core, f"fix(jit:{short}): regenerated", True, parent=lean.base)
    expect_status("regenerated extraction", lean.check(calls, short, fresh), 0, SUCCESS,
                  "lean extraction: fresh", core)
    expect_status("revision without script, checkout with script", lean.check(calls, short, absent), 0,
                  "lean extraction: no extraction", SUCCESS)
    expect_status("checkout differs from the revision", lean.check(calls, short, stale), 1,
                  f"differs from {stale} at", absent=(SUCCESS,))
    with open(os.path.join(h.repo, LEAN_CHECK), "w") as script:
        script.write("exit 77\n")
    expect_status("extraction script modified in checkout", lean.check(calls, short, fresh), 1,
                  f"differs from {fresh} at {LEAN_CHECK}", absent=("--inputs exited", SUCCESS))
    h.git("restore", "--", LEAN_CHECK)
    expect_status("refused verdicts skip the extraction",
                  lean.check(fixture({"att": attested(3, RunStatus.FAILED)}), short, fresh), 1,
                  "lean extraction: not judged", absent=(SUCCESS,))
    dependency = lean.change("crates/gf2-kernels-simd/src/lib.rs",
                             f"fix(jit:{short}): dependency change", parent=lean.base)
    core_manifest = "crates/gf2-core/Cargo.toml"
    with open(os.path.join(h.repo, core_manifest), "w") as f:
        f.write(manifest("gf2-core"))
    expect_status("checkout manifest hides a changed extraction dependency",
                  lean.check(calls, short, dependency), 1, "lean extraction: failed",
                  f"differs from {dependency} at {core_manifest}",
                  absent=("inputs unchanged", SUCCESS))
    h.git("restore", "--", core_manifest)
    unrelated = lean.change("other/x", f"fix(jit:{short}): unrelated", parent=lean.base)
    expect_status("unrelated change",
                  lean.check(calls, short, unrelated, env={"LEAN_TOOLS_DIR": h.store}), 0,
                  SUCCESS, "lean extraction: inputs unchanged")
    with open(os.path.join(h.repo, core), "a") as f:
        f.write("// later source change\n")
    expect_status("checkout source differs, range changes no input",
                  lean.check(calls, short, unrelated, env={"LEAN_TOOLS_DIR": h.store}), 0,
                  SUCCESS, "lean extraction: inputs unchanged")
    h.git("restore", "--", core)

    # REQ-01: a passing verify-lean run at the revision stands in for the check.
    no_tools = {"LEAN_TOOLS_DIR": h.store}
    h.git("checkout", "-q", "--detach", fresh)

    def lean_gate(run):
        return fixture({"att": attested(3), "verify-lean": run})

    expect_status("verify-lean verdict reused",
                  lean.check(lean_gate(executed("verify-lean", fresh, 5)), short, fresh,
                             env=no_tools), 0, SUCCESS,
                  f"lean extraction: reused: verify-lean passed at {fresh}", core)
    expect_status("issue without verify-lean gets the full check",
                  lean.check(calls, short, fresh, env=no_tools), 1, "lean extraction: failed",
                  "no verify-lean gate", "scripts/install-lean-tools.sh", absent=(SUCCESS,))
    expect_lean_fallback(fresh, fresh, "refused",
                         lambda runs, history: lean.check(fixture(runs, history), short, fresh))
    later = lean.change("other/x", f"fix(jit:{short}): unrelated tail", parent=fresh)
    expect_status("reuse across commits leaves required gate refused",
                  lean.check(lean_gate(executed("verify-lean", fresh, 5)), short, later,
                             env=no_tools), 1, "verify-lean: refused", "no declared inputs",
                  f"lean extraction: reused: verify-lean passed at {fresh}",
                  f"inputs identical at {later}", absent=(SUCCESS,))
    expect_status("changed inputs force a full check across commits",
                  lean.check(lean_gate(executed("verify-lean", lean.base, 5)), short, later,
                             env=no_tools), 1, "verify-lean: refused", "lean extraction: failed",
                  f"differing inputs: {core}", "scripts/install-lean-tools.sh", absent=(SUCCESS,))


if __name__ == "__main__":
    sys.exit(main())
