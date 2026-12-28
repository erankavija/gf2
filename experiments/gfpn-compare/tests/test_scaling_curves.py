import csv
import importlib.util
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

ARMS = json.loads((HERE.parent / "arms.json").read_text())
FEATURES = [["bench-seed", "parallel"]]
# A last argument selects the calling thread, as in the scaling-cell example.
HELPER = """#!/bin/sh
thread=main
case "$*" in *pool-worker) thread=pool-worker ;; esac
echo '{"ns_per_call": 5, "workers": 1, "calling_thread": "'$thread'"}'
"""


class ScalingHarness(unittest.TestCase):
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

    def curves(self, *extra, out="out"):
        return subprocess.run(
            [sys.executable, "-B", CURVES, self.root / out, "--field", "2^8", "--op", "gemm",
             "--order", "1024", "--workers", "1", "--arm", "gf2", "--both-threads", self.both_threads, *extra],
            env=dict(os.environ, CARGO_TARGET_DIR=str(self.root / "target"), GF2_EXT_ROOT=str(self.root)),
            capture_output=True, text=True)


class ScalingBuildTests(ScalingHarness):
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
        self.helper.write_text(HELPER.replace("$thread", "pool-worker"))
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


# Both clients of the scaling grid: logs its arguments, writes C.bin where the client writes its
# outputs and replies as a warmed sample when asked for one.
CLIENT = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
with open({log!r}, "a") as log:
    print(json.dumps([Path(sys.argv[0]).name, *args]), file=log)
if args[0] == "fixture":
    Path(args[4]).mkdir(parents=True)
    (Path(args[4]) / "fixture.json").write_text("{{}}")
    sys.exit()
if args[0] == "check":
    sys.exit((Path(args[5]) / "C.bin").read_text() != (Path(args[6]) / "C.bin").read_text())
if args[0] == "run":
    out, steady = Path(args[5]), "steady" in args
    reply = dict(calling_thread="main")
else:
    option = dict(zip(args[::2], args[1::2]))
    out, steady = Path(option["--out"]), "--warmup" in option
    reply = {{}}
out.mkdir(exist_ok=True)
(out / "C.bin").write_text({content!r})
reply.update(workers=1, ns_per_call={ns})
if steady:
    (out / "last").mkdir()
    (out / "last/C.bin").write_text({content!r})
    reply.update(calls=3, cold_ns=9)
print(json.dumps(reply))
"""


@unittest.skipUnless(Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq").exists(),
                     "the harness samples cpufreq")
class TimingModeTests(ScalingHarness):
    def setUp(self):
        super().setUp()
        self.log = self.root / "commands.jsonl"
        self.client(self.helper, 7)
        for index, command in enumerate(sorted({arm["command"][0] for arm in ARMS
                                                if "gemm/7^2" in arm["pairs"]})):
            self.client(Path(command.replace("${GF2_EXT_ROOT}", str(self.root))), 20 + index)
        self.record(FEATURES)

    def client(self, path, ns, content="c"):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(CLIENT.format(log=str(self.log), ns=ns, content=content))
        path.chmod(0o755)

    def grid(self, out, *extra):
        return self.curves("--field", "7^2", "--arm", "all", *extra, out=out)

    def rows(self, out):
        return [json.loads(line) for line in (self.root / out / "timings.jsonl").read_text().splitlines()]

    def commands(self):
        commands = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.log.unlink()
        return [command for command in commands if command[1] != "fixture"]

    def test_first_use_commands_ask_for_one_call(self):
        run = self.grid("out")
        self.assertEqual(run.returncode, 0, run.stderr)
        for command in self.commands():
            if command[1] == "run":
                self.assertEqual(command[1:5], ["run", "7^2", "gemm", "1024"])
                self.assertEqual(len(command), 7)
            else:
                self.assertEqual(command[-4:], ["--workers", "1", "--min-sample-ms", "0"])
        for row in self.rows("out"):
            self.assertEqual(row["timing_kind"], "first-use")
            self.assertFalse({"calls", "warmup_ns"} & set(row))

    def test_an_arm_whose_output_differs_from_gf2s_is_refused(self):
        arm = next(arm for arm in ARMS if "gemm/7^2" in arm["pairs"])
        self.client(Path(arm["command"][0].replace("${GF2_EXT_ROOT}", str(self.root))), 20, "other")
        run = self.grid("out", "--timing", "steady-state")
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("check", run.stderr)
        self.assertNotIn(arm["name"], [row["key"][-1] for row in self.rows("out")])

    def test_first_use_m4rie_commands_ask_for_one_call(self):
        spec = importlib.util.spec_from_file_location("scaling_curves", CURVES)
        curves = importlib.util.module_from_spec(spec)
        sys.path.insert(0, str(CURVES.parent))
        spec.loader.exec_module(curves)
        for op, tail in (("gemm", ["--warmup", "0", "--iters", "1"]), ("inv", ["--seed", str(curves.SEED)])):
            command = curves.m4rie("driver", "image", "auto", op, 64, [0], 60, "directory", False)
            self.assertEqual(command[-len(tail):], tail)
            self.assertNotIn("--steady-ms", command)
            self.assertIn("--steady-ms",
                          curves.m4rie("driver", "image", "auto", op, 64, [0], 60, "directory", True))

    def test_the_reference_is_the_winner_of_a_screen_of_the_same_kind(self):
        for out, kind in (("first", "first-use"), ("steady", "steady-state")):
            run = self.grid(out, "--timing", kind, "--arm", "reference")
            self.assertEqual(run.returncode, 0, run.stderr)
        run = self.grid("steady")
        self.assertIn("separate output directory", run.stderr)
        for kind, screen in (("steady-state", "first"), ("first-use", "steady")):
            run = self.grid("fixed", "--timing", kind, "--arm", "fixed",
                            "--winners-from", self.root / screen / "timings.jsonl")
            self.assertEqual(run.returncode, 2, run.stderr)
            self.assertIn("--winners-from", run.stderr)
        fastest = min(self.rows("steady"), key=lambda row: row["ns"])["key"][-1]
        run = self.grid("fixed", "--timing", "steady-state", "--arm", "fixed",
                        "--winners-from", self.root / "steady/timings.jsonl")
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual([row["key"][-1] for row in self.rows("fixed")], ["gf2", fastest])


if __name__ == "__main__":
    unittest.main()
