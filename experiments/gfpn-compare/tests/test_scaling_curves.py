import csv
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
CURVES = HERE.parent / "scaling-curves.py"
sys.path.insert(0, str(HERE.parents[1] / "common"))
import timed_build  # noqa: E402

FEATURES = [["bench-seed", "parallel"]]
# The seventh argument selects the calling thread, as in the scaling-cell example.
HELPER = """#!/bin/sh
echo '{"ns_per_call": 5, "workers": 1, "calling_thread": "'${7:-main}'"}'
"""


class ScalingBuildTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.helper = self.root / "target/release/examples/scaling-cell"
        self.helper.parent.mkdir(parents=True)
        self.helper.write_text(HELPER)
        self.helper.chmod(0o755)
        self.both_threads = self.root / "both-threads.json"
        self.both_threads.write_text(json.dumps(dict(scaling=[])))

    def record(self, features, **kernels):
        kernels = kernels or dict(gf2_kernels_simd_features=[[]])
        timed_build.record_path(self.helper).write_text(json.dumps(
            dict(sha256=timed_build.digest(self.helper), gf2_core_features=features,
                 gf2_coding_features=[], **kernels)))

    def curves(self, *extra):
        return subprocess.run(
            [sys.executable, "-B", CURVES, self.root / "out", "--field", "2^8", "--op", "gemm",
             "--order", "1024", "--workers", "1", "--arm", "gf2", "--both-threads", self.both_threads, *extra],
            env=dict(os.environ, CARGO_TARGET_DIR=str(self.root / "target"), GF2_EXT_ROOT=str(self.root)),
            capture_output=True, text=True)

    def test_an_unchecked_or_observing_helper_is_refused_before_timing(self):
        for features, reason in ((None, "is missing"), ([["test-support"]], "built with test-support")):
            with self.subTest(reason):
                if features:
                    self.record(features)
                run = self.curves()
                self.assertEqual(run.returncode, 2, run.stderr)
                self.assertIn(reason, run.stderr)
                self.assertFalse((self.root / "out").exists())

    def test_a_helper_without_checked_kernel_features_is_refused(self):
        for kernels, reason in ((dict(unrelated=None), "no gf2-kernels-simd features"),
                                (dict(gf2_kernels_simd_features=[["test-support"]]),
                                 "gf2-kernels-simd was built with test-support")):
            with self.subTest(reason):
                self.record(FEATURES, **kernels)
                run = self.curves()
                self.assertEqual(run.returncode, 2, run.stderr)
                self.assertIn(reason, run.stderr)

    @unittest.skipUnless(Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq").exists(),
                         "the harness samples cpufreq")
    def test_each_gf2_timing_records_the_feature_set(self):
        self.record(FEATURES)
        run = self.curves()
        self.assertEqual(run.returncode, 0, run.stderr)
        row, = map(json.loads, (self.root / "out/timings.jsonl").read_text().splitlines())
        self.assertEqual((row["ns"], row["gf2_core_features"], row["calling_thread"]), (5, FEATURES, "main"))
        self.assertEqual(row["timing_kind"], "first-use")

    @unittest.skipUnless(Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq").exists(),
                         "the harness samples cpufreq")
    def test_a_listed_cell_is_timed_from_both_threads(self):
        self.both_threads.write_text(json.dumps(dict(scaling=["2^8/gemm/n1024"])))
        self.record(FEATURES)
        run = self.curves()
        self.assertEqual(run.returncode, 0, run.stderr)
        rows = list(map(json.loads, (self.root / "out/timings.jsonl").read_text().splitlines()))
        self.assertEqual([(row["key"][-1], row["calling_thread"]) for row in rows],
                         [("gf2", "main"), ("gf2-pool-worker", "pool-worker")])
        with (self.root / "out/curves.csv").open() as stream:
            curve = next(row for row in csv.DictReader(stream) if row["field"] == "2^8" and row["operation"] == "gemm"
                         and row["order"] == "1024" and row["workers"] == "1")
        self.assertEqual((curve["gf2_ms"], curve["gf2_pool_worker_ms"]), ("5e-06", "5e-06"))
        self.assertEqual(curve["fastest_reference_ms"], "")
        self.assertEqual(curve["timing_kind"], "first-use")

    @unittest.skipUnless(Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq").exists(),
                         "the harness samples cpufreq")
    def test_a_call_from_another_thread_is_refused(self):
        self.helper.write_text(HELPER.replace("${7:-main}", "pool-worker"))
        self.record(FEATURES)
        run = self.curves()
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("calling thread", run.stderr)

    def test_an_unknown_cell_in_the_list_is_refused(self):
        self.both_threads.write_text(json.dumps(dict(scaling=["2^8/gemm/n1000"])))
        run = self.curves("--list")
        self.assertEqual(run.returncode, 2)
        self.assertIn("2^8/gemm/n1000", run.stderr)

    def test_the_committed_list_is_accepted(self):
        run = self.curves("--list", "--both-threads", HERE.parent / "both-threads.json")
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
