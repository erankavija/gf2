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


class ScalingBuildTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.helper = self.root / "target/release/examples/scaling-cell"
        self.helper.parent.mkdir(parents=True)
        self.helper.write_text("#!/bin/sh\necho '{\"ns_per_call\": 5, \"workers\": 1}'\n")
        self.helper.chmod(0o755)

    def record(self, features, **kernels):
        kernels = kernels or dict(gf2_kernels_simd_features=[[]])
        timed_build.record_path(self.helper).write_text(json.dumps(
            dict(sha256=timed_build.digest(self.helper), gf2_core_features=features, **kernels)))

    def curves(self):
        return subprocess.run(
            [sys.executable, "-B", CURVES, self.root / "out", "--field", "2^8", "--op", "gemm",
             "--order", "1024", "--workers", "1", "--arm", "gf2"],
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
        self.assertEqual((row["ns"], row["gf2_core_features"]), (5, FEATURES))


if __name__ == "__main__":
    unittest.main()
