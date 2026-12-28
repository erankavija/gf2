from __future__ import annotations

import json
import math
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parent / "scaling-verdict.py"
CURVES = HERE.parent / "scaling-curves.py"
FIXTURE = HERE / "fixtures" / "scaling-verdict"
SHA = {"gf2": "a" * 64, "flint": "b" * 64}
RT = {1: 100.0, 2: 60.0, 4: 40.0}
SKEW = {1: 0.01, 2: -0.01, 4: -0.01}
# cell -> time ratio gf2/reference at 1, 2 and 4 workers; the held and repeat readings sit +-SKEW
# around the point value, so every spread is 0.02 (level) and 0.04 (speedup).
CELLS = {
    ("7^2", "gemm", 1024): (0.5, 0.4, 0.3),     # pass
    ("7^2", "gemm", 2048): (0.5, 0.5, 2.0),     # time no
    ("7^2", "gemm", 4096): (1.005, 0.9, 0.8),   # time within, no lower point
    ("7^2", "ple", 1024): (0.5, 1.0, 1.005),    # estimate, filed, time within
    ("7^2", "ple", 2048): (0.3, 0.6, 0.7),      # evidenced, filed
    ("7^2", "ple", 4096): (0.3, 0.6, 0.7),      # evidenced, no remedy
    ("7^2", "inv", 1024): (0.3, 0.6, 0.7),      # landed, still below
    ("7^2", "inv", 2048): (0.3, 0.6, 0.7),      # estimate, no remedy
    ("7^2", "inv", 4096): (0.3, 0.6, 0.7),      # no cause entry
    ("31^2", "gemm", 1024): (0.5, 0.4, 0.3),    # disturbed reading with replacement
    ("31^2", "gemm", 2048): (0.5, 0.4, 0.3),    # digest mismatch
    ("31^2", "gemm", 4096): (0.5, 0.4, 0.3),    # one observation per point
}
SINGLE = ("31^2", "gemm", 4096)
DISTURBED = ("31^2", "gemm", 1024, 4, "gf2")


def synthetic():
    """Journals held, repeat, late (a rebuilt gf2) and rerun (the replacement) as row lists."""
    journals = {"held": {}, "repeat": {}, "late": {}, "rerun": {}}
    for cell, rho in CELLS.items():
        for w, ratio in zip((1, 2, 4), rho):
            for arm, ns in (("gf2", ratio * RT[w]), ("flint", RT[w])):
                skew = 0.0 if cell == SINGLE else SKEW[w]
                key = (*cell, w, arm)
                journals["held"][key] = ns * math.exp(skew)
                if cell != SINGLE:
                    journals["repeat"][key] = ns * math.exp(-skew)
    journals["rerun"][DISTURBED] = journals["repeat"][DISTURBED]
    journals["held"][DISTURBED] *= 10
    journals["late"][("31^2", "gemm", 2048, 2, "gf2")] = 10 * journals["held"][("31^2", "gemm", 2048, 2, "gf2")]
    return journals


def write_journals(root, journals):
    paths = []
    for name, rows in journals.items():
        (root / name).mkdir()
        (root / name / "timings.jsonl").write_text("".join(
            json.dumps(dict(key=list(key), ns=ns, sha256=("d" * 64 if name == "late" else SHA[key[4]])))
            + "\n" for key, ns in rows.items()))
        paths.append(root / name)
    return paths


SCRATCH = tempfile.TemporaryDirectory()
JOURNALS = write_journals(Path(SCRATCH.name), synthetic())


UNLISTED = Path(SCRATCH.name) / "unlisted.json"
UNLISTED.write_text(json.dumps({"scaling": []}))


def reduce(selection=FIXTURE / "selection.json", causes=FIXTURE / "causes.json", journals=JOURNALS,
           both_threads=UNLISTED):
    listed = ["--both-threads", both_threads] if both_threads else []
    run = subprocess.run([sys.executable, "-B", SCRIPT, "--selection", selection, "--causes", causes, *listed,
                          *journals], capture_output=True, text=True)
    if run.returncode:
        raise AssertionError(run.stderr)
    rows = {}
    for line in run.stdout.splitlines():
        tag, *fields = line.split("\t")
        rows.setdefault(tag, []).append(fields)
    return rows


def cells(rows):
    return {tuple(f[:3]): dict(zip(("reference", "time", "lower", "verdict", "transfer"), f[3:]))
            for f in rows["cell"]}


class Fixture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.rows = reduce()
        cls.cells = cells(cls.rows)

    def verdict(self, field, op, order):
        return self.cells[(field, op, str(order))]["verdict"]

    def test_passing_cell(self):
        cell = self.cells[("7^2", "gemm", "1024")]
        self.assertEqual((cell["time"], cell["lower"], cell["verdict"]), ("yes", "-", "pass"))

    def test_time_failure(self):
        cell = self.cells[("7^2", "gemm", "2048")]
        self.assertEqual((cell["time"], cell["verdict"]), ("no", "fail (time)"))

    def test_within_time_without_lower_speedup_point(self):
        cell = self.cells[("7^2", "gemm", "4096")]
        self.assertEqual((cell["time"], cell["lower"], cell["verdict"]), ("within", "-", "within"))

    def test_estimate_with_filed_remedy_and_within_time(self):
        cell = self.cells[("7^2", "ple", "1024")]
        self.assertEqual(cell["time"], "within")
        self.assertEqual(cell["verdict"], "milestone work; time within")

    def test_evidenced_cause_with_filed_remedy(self):
        self.assertEqual(self.verdict("7^2", "ple", 2048), "milestone work")

    def test_evidenced_cause_without_remedy_passes(self):
        cell = self.cells[("7^2", "ple", "4096")]
        self.assertEqual(cell["verdict"], "pass")
        self.assertTrue(cell["lower"].startswith("2 ") and " 4 " in cell["lower"] + " ")

    def test_landed_remedy_with_point_still_below_is_open(self):
        self.assertEqual(self.verdict("7^2", "inv", 1024), "open")

    def test_open_with_estimated_cause(self):
        self.assertEqual(self.verdict("7^2", "inv", 2048), "open")

    def test_open_without_cause_entry(self):
        self.assertEqual(self.verdict("7^2", "inv", 4096), "open")

    def test_point_classes_and_issue(self):
        points = {tuple(f[:4]): f for f in self.rows["point"]}
        by = lambda cell, w: dict(zip(("class", "evidence", "remedy"), points[(*cell, str(w))][-3:]))
        self.assertEqual(by(("7^2", "ple", "2048"), 2), dict(**{"class": "milestone"}, evidence="evidenced",
                                                             remedy="filed f1100001"))
        self.assertEqual(by(("7^2", "inv", "1024"), 4)["class"], "open")
        self.assertEqual(by(("7^2", "ple", "4096"), 2)["class"], "explained")

    def test_excluded_observation_and_replacement(self):
        self.assertEqual(self.verdict("31^2", "gemm", 1024), "pass")
        excluded, = self.rows["excluded"]
        self.assertEqual(excluded[:6], ["held", "31^2", "gemm", "1024", "4", "gf2"])
        self.assertIn("disturbed", excluded[-2])
        self.assertIn("rerun", excluded[-1])
        point = next(f for f in self.rows["point"] if f[:4] == ["31^2", "gemm", "1024", "4"])
        self.assertEqual(point[4:6], ["2", "2"])

    def test_without_selection_the_disturbed_reading_counts(self):
        with tempfile.TemporaryDirectory() as temp:
            selection = Path(temp) / "selection.json"
            selection.write_text(json.dumps({"digests": {"gf2": "aaaaaaaaaaaa", "flint": "bbbbbbbbbbbb"}, "exclude": []}))
            rows = reduce(selection=selection)
            self.assertNotEqual(cells(rows)[("31^2", "gemm", "1024")]["verdict"], "pass")

    def test_digest_mismatch_is_listed_apart(self):
        mismatch, = self.rows["digest-mismatch"]
        self.assertEqual(mismatch[:6], ["late", "31^2", "gemm", "2048", "2", "gf2"])
        self.assertEqual(self.verdict("31^2", "gemm", 2048), "pass")
        point = next(f for f in self.rows["point"] if f[:4] == ["31^2", "gemm", "2048", "2"])
        self.assertEqual(point[4:6], ["2", "2"])

    def test_an_undeclared_arm_is_rejected_by_name(self):
        with tempfile.TemporaryDirectory() as temp:
            selection = Path(temp) / "selection.json"
            selection.write_text(json.dumps({"digests": {"gf2": "aaaaaaaaaaaa"}}))
            with self.assertRaisesRegex(AssertionError, "flint"):
                reduce(selection=selection)

    def test_single_observations_label_the_transferred_spread(self):
        cell = self.cells[("31^2", "gemm", "4096")]
        self.assertEqual(cell["transfer"], "transferred")
        self.assertEqual(self.cells[("7^2", "gemm", "1024")]["transfer"], "-")
        self.assertEqual(cell["verdict"], "pass")

    def test_counts(self):
        counts = {f[0]: int(f[1]) for f in self.rows["count"]}
        self.assertEqual(counts, {"pass": 5, "fail (time)": 1, "milestone work": 2, "open": 3, "within": 1})
        self.assertEqual(self.rows["timing-kind"], [["first-use"]])


class CallingThreads(unittest.TestCase):
    """Main-thread and pool-worker readings of one cell reduce side by side."""

    @classmethod
    def setUpClass(cls):
        cell = ("7^2", "gemm", 1024)
        scratch = tempfile.TemporaryDirectory()
        cls.addClassCleanup(scratch.cleanup)
        cls.root = Path(scratch.name)
        for name, skew in (("held", 0.01), ("repeat", -0.01)):
            (cls.root / name).mkdir()
            rows = [dict(key=[*cell, w, arm], ns=ns * math.exp(skew * (1 if w == 1 else -1)), sha256=SHA[sha],
                         **({"calling_thread": thread} if name == "held" else {}))
                    for w, ns in RT.items()
                    for arm, ns, sha, thread in (("gf2", 0.5 * ns, "gf2", "main"),
                                                 ("gf2-pool-worker", 2 * ns, "gf2", "pool-worker"),
                                                 ("flint", ns, "flint", "main"))]
            (cls.root / name / "timings.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows))
        selection = cls.root / "selection.json"
        selection.write_text(json.dumps({"digests": {"gf2": "aaaaaaaaaaaa", "flint": "bbbbbbbbbbbb"}}))
        cls.rows = reduce(selection=selection, journals=[cls.root / "held", cls.root / "repeat"])

    def test_each_context_has_its_own_verdict_and_reference(self):
        main, = self.rows["cell"]
        pooled, = self.rows["pool-worker-cell"]
        self.assertEqual((main[3], main[6]), ("flint", "pass"))
        self.assertEqual((pooled[3], pooled[6]), ("flint", "fail (time)"))
        self.assertEqual(len(self.rows["pool-worker-point"]), 3)
        self.assertEqual(self.rows["threads-disagree"], [["7^2", "gemm", "1024", "pass", "fail (time)"]])

    def test_the_calling_thread_of_every_arm_is_stated(self):
        self.assertEqual(self.rows["calling-thread"], [
            ["flint", "main", "3"], ["flint", "unrecorded", "3"],
            ["gf2", "main", "3"], ["gf2", "unrecorded", "3"],
            ["gf2-pool-worker", "pool-worker", "3"], ["gf2-pool-worker", "unrecorded", "3"]])

    def test_older_journals_are_unrecorded(self):
        self.assertEqual({f[1] for f in reduce()["calling-thread"]}, {"unrecorded"})


class ListedCells(unittest.TestCase):
    """A cell listed for both calling threads passes only on two passing readings."""

    CELL = ("7^2", "ple", 1024)

    def verdict(self, pooled, both_threads=None, main=0.5):
        """The verdict line and counts for one main-thread ratio and pool-worker ratios by worker count."""
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name, skew in (("held", 0.01), ("repeat", -0.01)):
                (root / name).mkdir()
                rows = [(w, arm, ratio * RT[w], sha) for w in RT for arm, ratio, sha in (
                    ("gf2", main, "gf2"), ("flint", 1.0, "flint"),
                    *((("gf2-pool-worker", pooled[w], "gf2"),) if w in pooled else ()))]
                (root / name / "timings.jsonl").write_text("".join(json.dumps(dict(
                    key=[*self.CELL, w, arm], ns=ns * math.exp(skew * (1 if w == 1 else -1)), sha256=SHA[sha]))
                    + "\n" for w, arm, ns, sha in rows))
            selection, causes = root / "selection.json", root / "causes.json"
            selection.write_text(json.dumps({"digests": {"gf2": "aaaaaaaaaaaa", "flint": "bbbbbbbbbbbb"}}))
            causes.write_text(json.dumps({"causes": []}))
            rows = reduce(selection=selection, causes=causes, journals=[root / "held", root / "repeat"],
                          both_threads=both_threads)
        return rows["cell"][0][6], {f[0]: int(f[1]) for f in rows["count"] if f[1] != "0"}

    def test_two_passing_readings_pass(self):
        self.assertEqual(self.verdict({1: 0.5, 2: 0.5, 4: 0.5}), ("pass", {"pass": 1}))

    def test_the_bar_is_the_reference_time(self):
        # The interval of these journals reaches from 0.955 to below 1.
        self.assertEqual(self.verdict({1: 0.955, 2: 0.955, 4: 0.955}, main=0.955), ("pass", {"pass": 1}))

    def test_a_missing_reading_is_incomplete(self):
        self.assertEqual(self.verdict({}), ("incomplete", {"incomplete": 1}))
        self.assertEqual(self.verdict({1: 0.5, 2: 0.5}), ("incomplete", {"incomplete": 1}))

    def test_a_failing_pool_worker_decides(self):
        self.assertEqual(self.verdict({1: 0.5, 2: 2.0, 4: 2.0}), ("fail (time)", {"fail (time)": 1}))

    def test_an_unlisted_cell_needs_one_reading(self):
        self.assertEqual(self.verdict({}, UNLISTED), ("pass", {"pass": 1}))


class Contract(unittest.TestCase):
    def test_a_missing_cause_file_is_an_error(self):
        run = subprocess.run([sys.executable, "-B", SCRIPT, "--selection", FIXTURE / "selection.json",
                              *JOURNALS], capture_output=True, text=True)
        self.assertNotEqual(run.returncode, 0)

    def test_interval_and_speedup_of_one_point(self):
        point = next(f for f in reduce()["point"] if f[:4] == ["7^2", "gemm", "1024", "2"])
        ratio, ratio_interval, speedup, speedup_interval = map(float, point[6:10])
        self.assertAlmostEqual(ratio, 0.4, places=3)
        self.assertAlmostEqual(speedup, 0.5 / 0.4, places=3)
        self.assertGreater(ratio_interval, 1.0)
        self.assertGreater(speedup_interval, 1.0)

    def test_unknown_evidence_value_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            causes = Path(temp) / "causes.json"
            causes.write_text(json.dumps({"causes": [{"field": "7^2", "op": "ple", "order": 1024,
                                                       "workers": [2], "evidence": "guess", "remedy": "none"}]}))
            with self.assertRaises(AssertionError):
                reduce(causes=causes)

    def test_filed_remedy_requires_an_issue(self):
        with tempfile.TemporaryDirectory() as temp:
            causes = Path(temp) / "causes.json"
            causes.write_text(json.dumps({"causes": [{"field": "7^2", "op": "ple", "order": 1024,
                                                       "workers": [2], "evidence": "estimate", "remedy": "filed"}]}))
            with self.assertRaises(AssertionError):
                reduce(causes=causes)

    def test_exclusion_of_a_missing_observation_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            selection = Path(temp) / "selection.json"
            selection.write_text(json.dumps({"exclude": [{"journal": "held", "key": ["x", "gemm", 1, 1, "gf2"],
                                                          "reason": "disturbed"}]}))
            with self.assertRaises(AssertionError):
                reduce(selection=selection)


class ScalingArmSelection(unittest.TestCase):
    def list_arms(self, *args):
        with tempfile.TemporaryDirectory() as temp:
            return subprocess.run([sys.executable, "-B", CURVES, temp, "--list", *args],
                                  capture_output=True, text=True)

    def test_exact_sliced_blm_direct_selects_each_screened_build(self):
        workers = ("1", "2", "4", "6", "12")
        for order, label in (("2048", "m4ri-l2-256k"), ("4096", "m4ri-nosse2")):
            with self.subTest(order=order):
                arm = f"m4rie/{label}/sliced-blm-direct"
                run = self.list_arms("--arm", arm, "--order", order, "--workers", *workers)
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual([line.split() for line in run.stdout.splitlines()],
                                 [["2^8", "gemm", order, worker, arm] for worker in workers])

    def test_sliced_blm_direct_leaves_existing_reference_screens_unchanged(self):
        args = ("--field", "2^8", "--op", "gemm", "--order", "2048", "--workers", "1")
        for selection in ((), ("--arm", "reference"), ("--arm", "fixed"),
                          ("--arm", "fixed-reference")):
            with self.subTest(selection=selection):
                run = self.list_arms(*args, *selection)
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertIn("m4rie/m4ri-l2-256k/sliced-karatsuba", run.stdout.split())
                self.assertNotIn("sliced-blm-direct", run.stdout)


if __name__ == "__main__":
    unittest.main()
