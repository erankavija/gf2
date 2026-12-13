"""Self-test of the D-37 guard tools: python3 dev/scripts/d37_test.py, from the repository root."""

import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import d37
import d37_build as build
import d37_count as count
import d37_timed as timed


# Captured 2026-12-13 at perf_event_paranoid=2: `perf stat --no-big-num -x, -e task-clock -o FILE -- true` and
# `perf stat --no-big-num -x, -e instructions:u,page-faults:u -o FILE -- true`; Callgrind parts are from
# Valgrind 3.25.1 with `valgrind --tool=callgrind --dump-before=exit --callgrind-out-file=FILE -- true`.
PERF_TASK_CLOCK = """# started on Sun Dec 13 09:45:35 2026

0.81,msec,task-clock:u,811900,100.00,,
"""
PERF_TASK_CLOCK_LOW_PARANOIA = PERF_TASK_CLOCK.replace("task-clock:u", "task-clock")
PERF_COUNT = """# started on Sun Dec 13 09:45:35 2026

154176,,instructions:u,725220,100.00,,
55,,page-faults:u,725220,100.00,,
"""
PERF_COUNT_NO_BIG = """# started on Sun Dec 13 09:45:35 2026

154174,,instructions:u,473650,100.00,,
54,,page-faults:u,473650,100.00,,
"""
CALLGRIND_IR = """# callgrind format
version: 1
creator: callgrind-3.25.1
pid: 3152131
cmd:  true
part: 2


desc: I1 cache:
desc: D1 cache:
desc: LL cache:

desc: Timerange: Basic block 34822 - 35181
desc: Trigger: Program termination

positions: line
events: Ir
summary: 1427


totals: 1427
"""
CALLGRIND_IR1 = """# callgrind format
version: 1
creator: callgrind-3.25.1
pid: 3152131
cmd:  true
part: 1


desc: I1 cache:
desc: D1 cache:
desc: LL cache:

desc: Timerange: Basic block 0 - 34822
desc: Trigger: --dump-before=exit

positions: line
events: Ir
summary: 168014


totals: 168014
"""
CALLGRIND_IR = (CALLGRIND_IR.replace("desc: I1 cache:\n", "desc: I1 cache: \n")
                .replace("desc: D1 cache:\n", "desc: D1 cache: \n")
                .replace("desc: LL cache:\n", "desc: LL cache: \n"))
CALLGRIND_IR1 = (CALLGRIND_IR1.replace("desc: I1 cache:\n", "desc: I1 cache: \n")
                 .replace("desc: D1 cache:\n", "desc: D1 cache: \n")
                 .replace("desc: LL cache:\n", "desc: LL cache: \n"))


def perf_count_text(instructions, faults, fixture=PERF_COUNT):
    values = iter((instructions, faults))
    lines = []
    for line in fixture.splitlines(keepends=True):
        fields = line.rstrip("\n").split(",")
        if len(fields) > 2 and fields[2] in (count.IR, count.FAULT):
            fields[0] = str(next(values))
            line = ",".join(fields) + "\n"
        lines.append(line)
    return "".join(lines)


def task_clock_text(milliseconds, event="task-clock:u"):
    fixture = PERF_TASK_CLOCK if event.endswith(":u") else PERF_TASK_CLOCK_LOW_PARANOIA
    lines = []
    for line in fixture.splitlines(keepends=True):
        if line.startswith("0.81,"):
            fields = line.rstrip("\n").split(",")
            fields[0] = f"{milliseconds:.2f}"
            fields[3] = str(round(milliseconds * 1_000_000))
            line = ",".join(fields) + "\n"
        lines.append(line)
    return "".join(lines)


def callgrind_part(fixture, part, total):
    lines = []
    for line in fixture.splitlines(keepends=True):
        if line.startswith("part: "):
            line = f"part: {part}\n"
        elif line.startswith("summary: ") or line.startswith("totals: "):
            line = f"{line.split(':', 1)[0]}: {total}\n"
        lines.append(line)
    return "".join(lines)


def write_dump(out, index):
    (out / f"ir.{index}").write_text(callgrind_part(CALLGRIND_IR1, index, index * 10))


class Verdicts(unittest.TestCase):
    def test_instruction_edges(self):
        for base, bound in [(1000, 64), (900_000_000.0, 90)]:
            for delta, expected in [(-bound-1, "fall"), (-bound, "within"),
                                    (bound, "within"), (bound+1, "rise")]:
                with self.subTest(base=base, delta=delta):
                    result = count.instructions([base]*2, [base+delta]*2)
                    self.assertEqual(result["bound"], bound)
                    self.assertEqual(result["verdict"], expected)

    def test_bound_uses_largest_base_but_delta_uses_means(self):
        result = count.instructions([800_000_000, 1_000_000_000], [900_000_095]*2)
        self.assertEqual(result["verdict"], "within")
        self.assertEqual(result["delta"], 95)

    def test_fault_ranges(self):
        for tip, expected in [([21, 99], "within"), ([10, 11], "within"),
                              ([22, 23], "rise"), ([4, 8], "fall"), ([7, 9], "within")]:
            result = count.faults([10, 20], tip)
            self.assertEqual(result["verdict"], expected)
            self.assertEqual(result["overlap"], expected == "within")

    def test_fault_instability_selects_overlapping_ranges(self):
        readings = count.faults([1000, 2000], [1000, 2000])
        self.assertEqual(readings["verdict"], "within")
        self.assertTrue(readings["overlap"])
        self.assertTrue(readings["unstable"])
        unit = d37.GfpnCompare.parse("field/op/n1 one-core")
        records = {unit.key: dict(instructions=dict(verdict="within"), faults=readings)}
        self.assertEqual(timed.select_units([], records, d37.DEFAULT_DRIVER), [unit])

    def test_timed_selection_keeps_the_fixed_sample_and_all_rises(self):
        sample = d37.GfpnCompare.parse("sample/op/n1 one-core")
        units = [d37.GfpnCompare.parse(f"{name}/op/n1 one-core")
                 for name in ("ir-rise", "fault-rise", "fall", "within")]
        records = {unit.key: dict(instructions=dict(verdict=ir),
                                  faults=dict(verdict=fault, unstable=False))
                   for unit, ir, fault in zip(units, ("rise", "within", "fall", "within"),
                                              ("within", "rise", "within", "within"))}
        self.assertEqual(timed.select_units([sample, units[0]], records, d37.DEFAULT_DRIVER),
                         [sample, *units[:2]])

    def test_fault_instability_thresholds_in_either_arm(self):
        for values, expected in [([50, 149], False), ([99.5, 100.5], False),
                                 ([99, 101], True)]:
            for base, tip in ((values, [100, 100]), ([100, 100], values)):
                self.assertEqual(count.faults(base, tip)["unstable"], expected)

    def test_incomplete_counters(self):
        for invalid in [PERF_COUNT.splitlines()[-2], PERF_COUNT.replace("100.00", "90.00"),
                        PERF_COUNT.replace("154176", "<not counted>"),
                        PERF_COUNT.replace("instructions:u", "instructions")]:
            with self.assertRaises(ValueError):
                count.perf_values(invalid)

    def test_recorded_perf_outputs_and_task_clock_spellings(self):
        self.assertEqual(count.perf_values(PERF_COUNT), {count.IR: 154176, count.FAULT: 55})
        self.assertEqual(count.perf_values(PERF_COUNT_NO_BIG),
                         {count.IR: 154174, count.FAULT: 54})
        self.assertEqual(d37.task_clock_ns(PERF_TASK_CLOCK, "task-clock"), 810_000)
        # Perf uses the bare task-clock spelling at lower paranoid levels.
        self.assertEqual(d37.task_clock_ns(PERF_TASK_CLOCK_LOW_PARANOIA, "task-clock"), 810_000)
        with self.assertRaises(ValueError):
            d37.task_clock_ns(PERF_TASK_CLOCK.replace("task-clock:u", "task-cpu-clock"),
                              "task-clock")

    def test_paired_upper_skips_two_warmups(self):
        base = [99, 99, 100, 800]
        for last, expected in [(864, "within"), (865, "rise")]:
            result = count.paired(base, [1, 2, 164, last], 64)
            self.assertEqual(result["upper"], 64 + (last-864)*1.5)
            self.assertEqual(result["verdict"], expected)
        for tip in ([0, 0, 0], [1, 2, 3, 4, 5]):
            with self.assertRaises(ValueError):
                count.paired(base, tip, 64)

    def test_dump_index_and_completeness(self):
        with tempfile.TemporaryDirectory(dir=HERE) as tmp:
            out = Path(tmp)
            for i in [3, 1, 2, 5, 4, 6]:
                write_dump(out, i)
            self.assertEqual(count.read_calls(out, 2), [20, 30, 40, 50])
            (out / "ir.2-1").touch()
            with self.assertRaises(ValueError):
                count.read_calls(out, 2)
            (out / "ir.2-1").unlink()
            (out / "ir.3").write_text(CALLGRIND_IR1.replace("events: Ir", "events: Instructions"))
            with self.assertRaises(ValueError):
                count.read_calls(out, 2)
            (out / "ir.3").write_text(
                callgrind_part(CALLGRIND_IR1, 3, 30).replace(
                    "desc: Trigger: --dump-before=exit", "desc: Trigger: invented"))
            with self.assertRaises(ValueError):
                count.read_calls(out, 2)
            # Callgrind writes the termination dump to the unsuffixed file; a
            # numbered part with this trigger means the run ended early.
            (out / "ir.3").write_text(callgrind_part(CALLGRIND_IR, 3, 30))
            with self.assertRaises(ValueError):
                count.read_calls(out, 2)

    def test_undecided_only_above_and_strictly_over_five_percent(self):
        steady = [102]*5
        for base, expected in [([95, 100, 100, 100, 105], False),
                               ([94, 100, 100, 100, 100], True),
                               ([100, 100, 100, 100, 106], True),
                               ([98, 98, 100, 100, 100], True),
                               ([98, 99, 100, 101, 102], False)]:
            self.assertEqual(timed.reading(base, steady)["undecided"], expected)
        self.assertFalse(timed.reading([100]*5, [101]*4+[200])["undecided"])

    def test_d60_strict_gap_and_minimum_cluster_sizes(self):
        # D-60 permits either split of five rounds, but no singleton.
        for samples, expected in [([100, 101, 103, 104, 104], False),
                                  ([104, 100, 104, 101, 104], True),
                                  ([100, 100, 100, 103, 104], True),
                                  ([100, 100, 100, 100, 104], False)]:
            self.assertEqual(timed.reading([95]*5, samples)["undecided"], expected)

    def test_placement_and_strict_d59(self):
        decide = timed.decide
        self.assertEqual(decide(1, 1.01, "rise", .05, None), "pass")
        self.assertEqual(decide(1.02, 1.01, "within", 0, None), "placement")
        self.assertEqual(decide(1.02, 1.05, "within", 0, None), "block")
        self.assertEqual(decide(1.02, 1.00, "rise", .02, "f"), "block")
        self.assertEqual(decide(1.02, 1.00, "rise", .019, None), "needs-location")
        self.assertEqual(decide(1.02, 1.00, "rise", .019, "f"), "D-59")
        self.assertEqual(decide(1.00, 1.02, "rise", .019, "f"), "D-59")
        self.assertEqual(decide(1.02, 1.03, "rise", .001, "f"), "block")

    def test_d63_final_ratios_and_paired_faults_by_budget(self):
        core = d37.GfpnCompare.parse("field/op/n1 core-set")
        args = SimpleNamespace(units=[core.twin, core])
        within = count.faults([10, 10], [11, 11])
        rise = count.faults([10, 10], [12, 12])
        fewer = count.faults([10, 10], [8, 8])
        unstable_within = count.faults([100, 200], [150, 200])
        unstable_rise = count.faults([100, 200], [202, 300])
        for a6, a7, short, padded, one, many, expected in [
                (1, 1.02, -65, -91, unstable_within, unstable_rise, ("D-63", "block")),
                (1.01, 1.02, -65, -91, within, rise, ("D-63", "block")),
                (1.02, 1.01, -65, -91, rise, fewer, ("block", "D-63")),
                (1.01, 1.02, -65, -91, {}, {"verdict": "unknown"}, ("block", "block")),
                (1.011, 1.02, -65, -91, within, fewer, ("block", "block")),
                (1.01, 1, -65, -91, rise, rise, ("pass", "pass")),
                (1.01, 1.02, -64, -91, within, within, ("placement", "placement")),
                (1.01, 1.02, -65, -90, within, within, ("placement", "placement"))]:
            with self.subTest(a6=a6, a7=a7, short=short, padded=padded, expected=expected):
                ir = count.layout_count(
                    count.instructions([1000]*2, [1000 + short]*2),
                    count.instructions([900_000_000]*2, [900_000_000 + padded]*2))
                counts = {u.key: dict(fixture=None, inputs={}, instructions=ir, faults=faults)
                          for u, faults in zip(args.units, (one, many))}
                counts = json.loads(json.dumps(counts, default=float))
                rows = [dict(unit=u.key, alignment=alignment, ratio=ratio, undecided=undecided)
                        for u in args.units for alignment, ratio, undecided in
                        [(6, 1.03, True), (6, a6, False), (7, a7, False)]]
                with contextlib.redirect_stdout(io.StringIO()):
                    results = timed.time_units(args, None, counts, {}, None, rows)
                for unit, verdict in zip(args.units, expected):
                    result = results[unit.key]
                    self.assertEqual((result["a6"], result["a7"], result["verdict"]),
                                     (a6, a7, verdict))

    def test_layout_null_edges(self):
        for shift, expected in [(64, False), (-64, False), (65, True), (-65, True)]:
            result = count.layout([1000, 1000], [1000 + shift] * 2, 64)
            self.assertEqual((result["delta"], result["sensitive"]), (shift, expected))

    def test_unequal_exec_strings_are_refused(self):
        def side(size, env="e", cwd="/w"):
            record = dict(argv_bytes=size, path_bytes=[10+(size-100)//3]*3, env_bytes=10, env_sha256=env, cwd=cwd)
            return dict(short=dict(exec=record), long=dict(exec=record))
        count.check_exec(dict(base=side(100), tip=side(100), null=side(100), layout=side(148)))
        for row in (dict(base=side(100), tip=side(101)),
                    dict(base=side(100), tip=side(100), null=side(99)),
                    dict(base=side(100), tip=side(100), layout=side(100)),
                    dict(base=side(100), tip=side(100, env="f")),
                    dict(base=side(100), tip=side(100), layout=side(148, cwd="/x"))):
            with self.assertRaisesRegex(ValueError, "unequal"):
                count.check_exec(row)

    def test_layout_class_uses_both_lengths(self):
        for short_delta, padded_delta, expected, length in [
                (64, -64, "within", "short"), (-65, -64, "within", "padded"),
                (-65, -65, "fall", "padded"), (65, -80, "rise", "short"),
                (-65, 65, "rise", "padded"), (64, 65, "rise", "short")]:
            with self.subTest(short=short_delta, padded=padded_delta):
                short = count.instructions([1000] * 2, [1000 + short_delta] * 2)
                padded = count.instructions([1200] * 2, [1200 + padded_delta] * 2)
                result = count.layout_count(short, padded)
                self.assertEqual(result["verdict"], expected)
                self.assertEqual(result["deltas"], dict(short=short_delta, padded=padded_delta))
                self.assertEqual(result["length"], length)
                self.assertEqual(float(result["relative"][length]),
                                 max(short_delta / 1000, padded_delta / 1200))

    def test_schedule(self):
        self.assertEqual(list(timed.schedule()), [
            (alignment, side) for alignment in (6, 7)
            for side in "base tip tip base base tip tip base base tip".split()
        ])


HERE = Path(__file__).resolve().parent


DENSE_HEADER = "harness\targuments\tcarrier\tseed_a\tseed_b\tbudget\tfixture"
DENSE_INVERSE = ("fieldmatrix_dense\t--dense-cell invert 0x11d 64 --seed 12648430\t"
                 "Gf2mWide<1,Poly11d>\t12648430\t-\tone-core\tuniform")
DENSE_M31 = ("fieldmatrix_gemm\t--test ^gemm/Fp_M31/Fp_M31/16$\tFp_M31\t"
             "14998965907096525217\t13522574482209246213\tcore-set\tsquare")


class WitnessRun(unittest.TestCase):
    def setUp(self):
        scratch = HERE / "__pycache__"
        scratch.mkdir(exist_ok=True)
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(dir=scratch)))
        self.arms = self.root / "arms"
        self.units = self.root / "units"
        self.units.write_text("field/op/n1\tcore-set-tower\n")
        self.counts = self.root / "count"
        self.results = self.root / "timed"
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))

    def witnesses(self):
        for alignment in d37.ALIGNMENTS:
            for side in d37.SIDES:
                dest = d37.arm_path(self.arms, side, alignment)
                dest.mkdir(parents=True)
                (dest / d37.ARM).write_text(f"{side}-{alignment}")
                (dest / d37.FIXTURE).write_text("fixture")
                (dest / "gfpn-compare").write_text("driver")
        (self.arms / "build.json").write_text(json.dumps(
            dict(driver="gfpn-compare", sha256=d37.fingerprints(self.arms))))

    def test_build_paths_flags_and_external_comparison(self):
        target = self.root / "target"
        release = target / "release"
        release.mkdir(parents=True)
        checkout = self.root / "checkout"
        script = self.root / "compare.py"
        script.write_text("import repository_files, sys\nprint(*sys.argv[1:])\nsys.exit(3)\n")
        for alignment in d37.ALIGNMENTS:
            for side in d37.SIDES:
                for name in (d37.ARM, d37.FIXTURE, "gfpn-compare"):
                    (release / name).write_text(f"{side}-{alignment}")
                with patch.object(subprocess, "run") as invoke:
                    flags = build.build(self.arms, side, checkout, target, alignment, {})
                self.assertEqual(invoke.call_args.kwargs["cwd"], checkout)
                env = invoke.call_args.kwargs["env"]
                self.assertEqual(env["CARGO_TARGET_DIR"], str(target))
                self.assertEqual(env["RUSTFLAGS"], flags)
                self.assertIn(f"-align-all-functions={alignment}", flags)
                self.assertIn("-align-loops=64", flags)
                self.assertIn(f"--remap-path-prefix={checkout}=/gf2-d37", flags)
            self.assertEqual(build.compare(script, self.arms, alignment), 3)
            paths = (self.arms / f"comparison-a{alignment}.txt").read_text().split()
            self.assertEqual([Path(p).read_text() for p in paths],
                             [f"base-{alignment}", f"tip-{alignment}"])

    def test_paths_units_and_digest_mismatch(self):
        with self.assertRaises(ValueError):
            d37.external(HERE / "evidence")
        stray = self.root / "stray"
        (stray / ".git").mkdir(parents=True)
        self.assertEqual(d37.external(stray / "out"), stray / "out")
        self.units.write_text("a one-core\nb\tcore-set-tower\n")
        a, b = d37.units(self.units)
        self.assertEqual(a, a.twin)
        self.assertEqual(b.twin.key, "b one-core-tower")
        self.witnesses()
        (d37.arm_path(self.arms, "tip", 6) / d37.ARM).write_text("replacement")
        with self.assertRaisesRegex(ValueError, "digests"):
            self.run_count()

    def test_gate_discards_both_sides_on_load_change(self):
        args = SimpleNamespace(lock=self.root / "lock", reps=2, load_max=4)
        with (patch.object(os, "getloadavg", side_effect=[(v,) for v in [4, 1, 4, 1, 1, 1, 1]]),
              patch.object(count.time, "sleep"), patch.object(count, "check_exec"),
              patch.object(count, "slope", side_effect=range(6))):
            rows = count.repetitions(args, None, None, None, False)
        self.assertEqual([(r["base"], r["tip"]) for r in rows], [(2, 3), (5, 4)])

    def test_timed_gate_logs_wait_sample_times_and_summary(self):
        blocked = "R 4321 cargo\nR 777 cc1plus\nT 555 make\n"
        clear = "T 4321 cargo\nT 777 cc1plus\nt 555 make\n"
        expected_reason = {"processes": [{"name": "cargo", "pid": 4321},
                                         {"name": "cc1plus", "pid": 777}]}
        with (patch.object(os, "getloadavg", return_value=(0, 0, 0)),
              patch.object(subprocess, "check_output", return_value=blocked)):
            self.assertEqual(timed.quiet(), expected_reason)

        class FakeClock:
            epoch = 1_700_000_000
            elapsed = 0

            def time(self):
                return self.epoch + self.elapsed

            def monotonic(self):
                return self.elapsed

        log = self.results / "run.jsonl"
        clock = FakeClock()
        ps_checks = 0
        calls = []

        def check_output(cmd, **kwargs):
            nonlocal ps_checks
            if cmd[0] == "ps":
                self.assertEqual(cmd, ["ps", "-eo", "stat=,pid=,comm="])
                ps_checks += 1
                clock.elapsed += 0.125
                return blocked if ps_checks == 1 else clear
            if not calls:
                wait, load_wait = map(json.loads, log.read_text().splitlines())
                self.assertEqual(wait["reason"], expected_reason)
                self.assertEqual(load_wait["reason"], {"load_1m": 4.25})
            calls.append(cmd)
            return "clock: held=yes\n{}\n"

        class Unit:
            key = "stub/unit"

            def lane(self, args):
                return "3", 1

            def command(self, arm, fx, out, workers, size):
                return ["witness"]

            def sample(self, output, workers, size):
                return {"ns_per_call": 100, "inputs": {}}

            def timed(self, run, out):
                result = run(1, [])
                clock.elapsed += 0.25
                return result["ns_per_call"]

        self.results.mkdir()
        stderr = io.StringIO()
        args = SimpleNamespace(dry=False, cpu=3, arms=self.arms, out=self.results,
                               view=lambda path: path)

        def sleep(seconds):
            clock.elapsed += seconds

        loads = [(0, 0, 0), (4.25, 0, 0)] + [(0, 0, 0)] * 20
        with (patch.object(os, "getloadavg", side_effect=loads),
              patch.object(subprocess, "check_output", side_effect=check_output),
              contextlib.redirect_stderr(stderr)):
            result = timed.measure(args, Path("/wrapper"), Unit(), None, {}, 6,
                                   ["base", "tip"] * 5, log, sleep=sleep, clock=clock)
            timed.report_wait_summary(log)

        wait, load_wait, *samples = map(json.loads, log.read_text().splitlines())
        self.assertEqual(wait["event"], "quiet-wait")
        self.assertEqual(wait["reason"], expected_reason)
        self.assertEqual(wait["time"], "2023-11-14T22:13:20.125Z")
        self.assertEqual(wait["duration_seconds"], 20)
        self.assertEqual(load_wait["duration_seconds"], 20)
        self.assertEqual(samples[0]["started_at"], "2023-11-14T22:14:00.250Z")
        self.assertEqual(samples[0]["ended_at"], "2023-11-14T22:14:00.500Z")
        self.assertTrue(all(sample["event"] == "sample" for sample in samples))
        self.assertTrue(all(sample["status"] == "accepted" for sample in samples))
        self.assertEqual(result["base_ns"], [100] * 5)
        self.assertEqual(len(samples), 10)
        self.assertEqual(calls, [[Path("/wrapper"), "witness"]] * 10)
        *logged_waits, summary = map(json.loads, stderr.getvalue().splitlines())
        self.assertEqual(logged_waits, [wait, load_wait])
        self.assertEqual((summary["quiet_wait_seconds"], summary["quiet_waits"]), (40, 2))

    def test_requires_window_and_held_clock(self):
        argv = ["timed", self.arms, self.units, self.results, "--counts", self.counts]
        for window, unheld in [("", "0"), ("1", "1")]:
            error = io.StringIO()
            with (patch.object(sys, "argv", list(map(str, argv))),
                  patch.dict(os.environ, GF2_BENCH_WINDOW=window, GF2_CLOCK_UNHELD=unheld),
                  contextlib.redirect_stderr(error), self.assertRaises(SystemExit)):
                timed.main()
            self.assertIn("requires a held-clock benchmark window", error.getvalue())

    def run_count(self, driver="gfpn-compare", *extra):
        argv = ["count", self.arms, self.units, self.counts, "--cpu", "3", "--lock",
                self.root / "lock", "--paired-callgrind", "2", "--driver", driver, *extra]
        with patch.object(sys, "argv", list(map(str, argv))):
            count.main()

    def run_timed(self, driver="gfpn-compare", dry=False, locations=None):
        argv = ["timed", self.arms, self.units, self.results, "--counts", self.counts,
                "--driver", driver, *(["--cpu", "3", "--dry"] if dry else [])]
        if locations is not None:
            argv.extend(["--locations", locations])
        window = dict(GF2_BENCH_WINDOW="", GF2_CLOCK_UNHELD="1") if dry else dict(
            GF2_BENCH_WINDOW="1", GF2_CLOCK_UNHELD="0")
        with (patch.object(sys, "argv", list(map(str, argv))), patch.dict(os.environ, window),
              contextlib.redirect_stderr(io.StringIO()) as stderr):
            timed.main()
        return json.loads(stderr.getvalue().splitlines()[-1])

    def test_dense_exact_units(self):
        self.units.write_text(DENSE_HEADER + "\n" + DENSE_INVERSE + "\n" + DENSE_M31)
        inverse, product = d37.units(self.units, "dense")
        self.assertEqual(inverse.key, DENSE_INVERSE)
        self.assertEqual(product.twin.key, DENSE_M31.replace("core-set", "one-core"))
        for bad in (DENSE_M31.replace("16$", "1.*$"), DENSE_M31.replace("16$", "16"),
                    DENSE_M31.replace("core-set", "one-core-tower"),
                    DENSE_INVERSE.replace("--seed", "--seed 2 --seed"),
                    DENSE_INVERSE.replace("invert", "inv"), DENSE_M31 + "\n" + DENSE_M31,
                    DENSE_M31 + "\n" + DENSE_M31.replace("square", "duplicate"),
                    DENSE_INVERSE + "\n" + DENSE_INVERSE.replace("30", "31").replace(
                        "one-core", "core-set")):
            self.units.write_text(bad)
            with self.subTest(row=bad), self.assertRaises(ValueError):
                d37.units(self.units, "dense")

    def test_dense_layout_and_dump_cardinality(self):
        base = d37.exec_record([Path("/arm/witness"), "--d37", "1"], {})
        for pad in (16, 17):
            padded = d37.exec_record([Path("/arm/" + "-" * pad + "witness"), "--d37", "1"], {})
            row = dict(base=base, tip=base, null=base, layout=padded, layout_tip=padded,
                       layout_null=padded)
            if pad == 16:
                count.check_exec_records(row)
                row["layout_null"] = dict(padded, env_sha256="changed")
            with self.assertRaisesRegex(ValueError, "unequal"):
                count.check_exec_records(row)
        for i in range(1, 7):
            write_dump(self.root, i)
        with self.assertRaisesRegex(ValueError, "dump"):
            count.read_calls(self.root, 2, exact=True)
        (self.root / "ir.6").unlink()
        self.assertEqual(count.read_calls(self.root, 2, exact=True), [20, 30, 40, 50])
        (self.root / "ir.2").unlink()
        with self.assertRaisesRegex(ValueError, "dump"):
            count.read_calls(self.root, 2, exact=True)

    def dense_witnesses(self):
        for alignment in d37.ALIGNMENTS:
            for side in d37.SIDES:
                dest = d37.arm_path(self.arms, side, alignment)
                dest.mkdir(parents=True)
                for name in d37.Dense.binaries:
                    (dest / name).write_text(f"{side}-{alignment}")
        (self.arms / "build.json").write_text(json.dumps(
            dict(driver="dense", sha256=d37.fingerprints(self.arms, "dense"))))

    def test_dense_build_uses_cargo_artifacts(self):
        target = self.root / "target"
        target.mkdir()
        artifacts = []
        for name in d37.Dense.binaries:
            path = target / f"{name}-hash"
            path.write_text(name)
            artifacts.append(json.dumps(dict(reason="compiler-artifact",
                                             target=dict(name=name, kind=["bench"]),
                                             executable=str(path))))
        for messages, valid in ((artifacts[:1], False), (artifacts * 2, False), (artifacts, True)):
            log = target / "build.log"
            log.write_text("\n".join(messages))
            if not valid:
                with self.assertRaises(ValueError):
                    build.bench_artifacts(log)
        def cargo(cmd, **kwargs):
            self.assertIn("--message-format=json-render-diagnostics", cmd)
            self.assertIn("parallel", cmd)
            self.assertEqual(cmd.count("--bench"), 2)
            kwargs["stdout"].write(log.read_text())

        with patch.object(subprocess, "run", cargo):
            for alignment in d37.ALIGNMENTS:
                for side in d37.SIDES:
                    build.build(self.arms, side, self.root, target, alignment, {}, "dense")
                    for name in d37.Dense.binaries:
                        self.assertEqual((d37.arm_path(self.arms, side, alignment) / name).read_text(),
                                         name)
        self.assertEqual(len(d37.fingerprints(self.arms, "dense")), 8)

    def test_dense_inversion_rejects_tip_and_bad_baseline(self):
        self.dense_witnesses()
        self.units.write_text(DENSE_INVERSE)
        unit = d37.Dense.parse(DENSE_INVERSE)
        for side, status in (("base", 2), ("tip", 3)):
            seen = []
            def witness(cmd, **kwargs):
                seen.append(cmd)
                if d37.SIDE_DIRS[side] in cmd[3].parts:
                    raise subprocess.CalledProcessError(status, cmd)
                return json.dumps(dict(calls=1, elapsed_ns=123, after_first_ns=0, inputs=unit.inputs, workers=1))
            self.counts = self.root / side
            with (patch.object(subprocess, "check_output", witness),
                  self.assertRaises(subprocess.CalledProcessError)):
                self.run_count("dense")
            self.assertEqual({cmd[-1] for cmd in seen}, {"12648430"})
            self.assertFalse((self.counts / "run.jsonl").exists())

    def test_dense_pins_nulls_paired_counts_budget_timing_and_resume(self):
        self.dense_witnesses()
        core = d37.Dense.parse(DENSE_INVERSE.replace("one-core", "core-set"))
        self.units.write_text(core.key)
        singular = core.seed_a
        inputs = core._replace(pin=singular + 1).inputs
        profiles, timings, probes = [], [], []
        padded_bases = 0

        def witness(cmd, **kwargs):
            nonlocal padded_bases
            if cmd[0] == "nm":
                return "0000 t test_d37_invoke\n"
            exe, _, calls, *arguments = cmd[cmd.index("--d37")-1:]
            workers = int(kwargs["env"]["RAYON_NUM_THREADS"])
            tip = d37.SIDE_DIRS["tip"] in exe.parts
            padded = "-" * d37.LAYOUT_PAD in str(exe)
            calls = int(calls)
            seed = int(arguments[-1])
            elapsed = calls * 100_000_000
            after_first = max(0, calls - 1) * 100_000_000
            prefix = ""
            if "perf" in cmd:
                self.assertEqual(cmd[2], "3" if workers == 1 else "6-11")
                self.assertIn(calls, (0, 1, 3))
                setup = 30_000 if tip else 4_000
                # Only the padded baseline duplicate is noisy. Each 0/1/3 batch
                # counts a different fixed setup for the two arms.
                if padded and not tip and calls == 0:
                    padded_bases += 1
                noisy = padded and not tip and padded_bases % 2 == 0
                elapsed += 900_000_000 if calls else 0
                instructions = setup + calls * (1000 + 100 * noisy)
                faults = 17 + calls * (4 if workers > 1 and tip else 1)
                cmd[cmd.index("-o")+1].write_text(perf_count_text(instructions, faults))
            elif "valgrind" in cmd:
                self.assertIn("--dump-before=test_d37_invoke", cmd)
                self.assertIn("--separate-threads=no", cmd)
                self.assertEqual((workers, calls), (1, 5))
                profiles.append((tip, padded))
                dest = next(str(s).split("=")[1] for s in cmd
                            if str(s).startswith("--callgrind-out-file="))
                for i in range(1, calls + 1):
                    total = (1 if tip else 900) if i < 4 else 1000 + 65 * (tip and padded)
                    Path(f"{dest}.{i}").write_text(callgrind_part(CALLGRIND_IR1, i, total))
            elif cmd[0] == "taskset":
                probes.append((exe, workers, seed))
                if seed == singular:
                    raise subprocess.CalledProcessError(3, cmd)
            else:
                self.assertEqual(cmd[0].name, "ccx1-bench-flock.sh")
                self.assertEqual(calls, 5)
                timings.append((exe.parent.name, tip, workers))
                prefix = "clock: held=yes\n"
                elapsed *= 2 if tip else 1
            self.assertEqual(seed, singular + 1)
            return prefix + json.dumps(dict(workers=workers, inputs=inputs, calls=calls,
                                            elapsed_ns=elapsed, after_first_ns=after_first))

        with (patch.dict(os.environ, GF2_CCX1_CPUS="6-11"),
              patch.object(subprocess, "check_output", witness),
              patch.object(os, "getloadavg", return_value=(0, 0, 0)),
              patch.object(timed, "quiet", return_value=None)):
            self.run_count("dense", "--preflight-only")
            self.assertEqual(len(probes), 9)
            header, rejected, accepted, other = map(
                json.loads, (self.counts / "preflight.jsonl").read_text().splitlines())
            self.assertTrue(rejected["singular"])
            self.assertEqual(rejected["inputs"]["seed_a"], singular)
            self.assertEqual(accepted["inputs"], other["inputs"])
            self.assertFalse((self.counts / "run.jsonl").exists())
            self.run_count("dense")
            self.run_count("dense")
            with (patch.object(timed, "quiet", side_effect=[None, {"load_1m": 10}] + [None]*100),
                  patch.object(timed.time, "sleep")):
                self.run_timed("dense")
            self.run_timed("dense")
            rows = list(map(json.loads, (self.results / "run.jsonl").read_text().splitlines()))
            self.assertEqual(len([r for r in rows if r.get("event") == "quiet-wait"]), 1)
            void, = [r for r in rows if r.get("status") == "void"]
            self.assertEqual((void["calls"], void["elapsed_ns"]), (5, 500_000_000))
            self.assertEqual(len(probes), 9)
            self.assertEqual(profiles, [(False, False), (True, False), (False, True), (True, True)])
            self.assertEqual(len(timings), 41)
            self.assertEqual({(a, w) for a, _, w in timings},
                             {(a, w) for a in ("a6", "a7") for w in (1, 6)})
            preflight = self.counts / "preflight.jsonl"
            original = preflight.read_text()
            preflight.write_text(original.replace(str(singular + 1), str(singular + 2)))
            with self.assertRaisesRegex(ValueError, "inconsistent preflight"):
                self.run_count("dense")
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                self.run_timed("dense")
            preflight.write_text(original)
            self.units.write_text(DENSE_INVERSE)
            with self.assertRaisesRegex(ValueError, "configuration"):
                self.run_count("dense")
        _, twin, core_row = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
        self.assertEqual(twin["source"], "callgrind")
        self.assertEqual((twin["null_spread"], twin["padded_null_spread"]), (0, 100))
        self.assertEqual(twin["perf"]["delta"], 0)
        self.assertEqual(twin["callgrind"]["padded"]["upper"], 65)
        self.assertEqual(twin["instructions"]["verdict"], "rise")
        self.assertEqual(core_row["instructions"], twin["instructions"])
        self.assertEqual(core_row["inputs"], inputs)
        self.assertEqual(core_row["faults"]["verdict"], "rise")
        self.assertEqual(twin["faults"]["verdict"], "within")
        for record in (twin, core_row):
            for row in record["repetitions"]:
                self.assertEqual(row["tip"]["setup"][count.IR], 30_000)
                self.assertEqual(row["base"]["setup"][count.IR], 4_000)
                self.assertEqual(row["layout_null"]["setup"]["calls"], 0)
        results = json.loads((self.results / "timed.json").read_text())
        self.assertEqual(results[core.key]["verdict"], "block")

    def test_dense_mismatched_triplets_and_zero_call_difference(self):
        unit = d37.Dense.parse(DENSE_M31)
        valid = dict(calls=1, workers=1, inputs=unit.inputs, elapsed_ns=120, after_first_ns=0)
        for args in (dict(calls=0), dict(workers=2), dict(inputs=dict(unit.inputs, seed_b=1)),
                     dict(inputs=dict(unit.inputs, carrier="other")), dict(elapsed_ns=0)):
            with self.assertRaises(ValueError):
                unit.sample(json.dumps(dict(valid, **args)), 1, 1)
        args = SimpleNamespace(cpu=3, view=lambda path, pad: path, arms=self.arms)
        with (patch.object(subprocess, "check_output", return_value=""),
              patch.object(d37.Dense, "sample", return_value=valid),
              patch.object(count, "perf_values", return_value={}),
              self.assertRaisesRegex(ValueError, "call-count difference")):
            (self.root / "perf.csv").touch()
            count.slope(args, unit.twin, None, "base", self.root)

    def test_elimination_units(self):
        for mode in ("rref", "rref-right", "invert", "rank", "solve", "ple", "ordered", "other"):
            line = f"{mode} 64 101"
            self.units.write_text(line)
            unit, = d37.units(self.units, "elimination_perfstat")
            self.assertEqual(unit.key, line)
            self.assertEqual(unit.command(self.root, None, None, 1, 101),
                             [self.root / "elimination_perfstat", mode, "64", "101"])
        for invalid in ("ple 64 1", "rref 64 3 2"):
            self.units.write_text(invalid)
            with self.assertRaises(ValueError):
                d37.units(self.units, "elimination_perfstat")

    def test_elimination_profile_pairs_after_warmup(self):
        unit = d37.EliminationPerfstat.parse("invert 256 101 4 8192")
        views = d37.Views(arm=self.arms, out=self.root)
        self.addCleanup(views.close)
        args = SimpleNamespace(cpu=3, arms=self.arms, paired_callgrind=3, view=views)
        out = self.root / "profile"
        pad = d37.LAYOUT_PAD
        with patch.object(subprocess, "Popen") as launch:
            proc = launch.return_value.__enter__.return_value
            proc.poll.return_value = proc.returncode = 0

            def dumps(cmd, **kwargs):
                self.assertIn("--separate-threads=no", cmd)
                self.assertIn("--dump-before=*20elimination_perfstat4mains_*", cmd)
                self.assertIn(f"--callgrind-out-file={views(out, pad)}/ir", cmd)
                self.assertEqual(cmd[-6].parent, views(d37.arm_path(self.arms, "base", 6), pad))
                self.assertEqual(cmd[-5:], ["invert", "256", "5", "4", "8192"])
                for i in range(1, 7):
                    write_dump(out, i)
                return launch.return_value

            launch.side_effect = dumps
            run = count.callgrind(args, unit, None, "base", out, pad)
            self.assertEqual(run["calls"][2:], [40, 50, 60])

    def test_elimination_refuses_missing_modes_before_counting(self):
        driver = "elimination_perfstat"
        self.units.write_text("rref 64 10\nple 64 101\nordered 64 101\nple 128 11\n")
        for alignment in d37.ALIGNMENTS:
            for side in d37.SIDES:
                arm = d37.arm_path(self.arms, side, alignment)
                arm.mkdir(parents=True)
                (arm / driver).write_text(side)
        (self.arms / "build.json").write_text(json.dumps(
            dict(driver=driver, sha256=d37.fingerprints(self.arms, driver))))
        probes = []

        def witness(cmd, **kwargs):
            exe, mode, order, calls = cmd
            self.assertEqual((order, calls), ("1", "1"))
            probes.append((exe, mode))
            if exe.read_text() == "tip" and mode in ("ple", "ordered"):
                raise subprocess.CalledProcessError(2, cmd, output="operation must be supported")
            return f"{mode},1,12648430,1,0.0040 ms/call mean,0.0030 ms/call min"

        with (patch.object(subprocess, "check_output", witness),
              patch.object(count, "run_units") as run_units,
              self.assertRaisesRegex(ValueError, r"tip.*(ordered.*ple|ple.*ordered)")):
            self.run_count(driver)
        run_units.assert_not_called()
        self.assertFalse(self.counts.exists())
        self.assertEqual(sorted(probes), sorted(
            (d37.arm_path(self.arms, side, alignment) / driver, mode)
            for side in d37.SIDES for alignment in d37.ALIGNMENTS
            for mode in ("rref", "ple", "ordered")))

    def test_elimination_build_count_and_timed(self):
        driver = "elimination_perfstat"
        self.units.write_text("ordered 64 101\nrref-right 256 21 4 8192\n")
        target = self.root / "target"
        example = target / "release" / "examples" / "elimination_perfstat"
        example.parent.mkdir(parents=True)
        example.write_text("capable witness")
        for alignment in d37.ALIGNMENTS:
            for side in d37.SIDES:
                with patch.object(subprocess, "run") as invoke:
                    build.build(self.arms, side, self.root, target, alignment, {}, driver)
                self.assertEqual(invoke.call_args.args[0][-4:],
                                 ["-p", "gf2-core", "--example", example.name])
        (self.arms / "build.json").write_text(json.dumps(
            dict(driver=driver, sha256=d37.fingerprints(self.arms, driver))))
        def witness(cmd):
            exe, mode, n, k, *schedule = cmd
            self.assertEqual(exe.read_text(), "capable witness")
            self.assertIn((mode, n, schedule), [("ordered", "64", []), ("ordered", "1", []),
                                               ("rref-right", "256", ["4", "8192"]),
                                               ("rref-right", "1", ["4", "8192"])])
            suffix = ",checksum=0123456789abcdef" if mode == "ordered" else ""
            return f"{mode},{n},12648430,{k},0.0040 ms/call mean,0.0030 ms/call min{suffix}"

        def run(cmd, **kwargs):
            if "perf" not in cmd:
                return witness(cmd)
            argv = cmd[cmd.index("--")+1:]
            k = int(argv[3])
            stats = cmd[cmd.index("-o")+1]
            output = witness(argv)
            if "task-clock" in cmd:
                ms = 10 + k * (2 if d37.SIDE_DIRS["tip"] in argv[0].parts else 1)
                # The bare spelling is perf's form at lower paranoid levels.
                event = "task-clock:u" if k == 1 else "task-clock"
                stats.write_text(task_clock_text(ms, event))
                if cmd[0] == "taskset":
                    self.assertEqual(cmd[1:4], ["-c", "3", "perf"])
                    return output
                self.assertEqual(cmd[0].name, "ccx1-bench-flock.sh")
                return "clock: held=yes\n" + output
            padded = "-" * d37.LAYOUT_PAD in str(argv[0])
            tip = d37.SIDE_DIRS["tip"] in argv[0].parts
            ir = 1600 if padded and tip and argv[1] == "ordered" else 1500
            stats.write_text(perf_count_text(500 + k * ir, 100 + 2 * k))
            return output

        with (patch.object(subprocess, "check_output", run),
              patch.object(os, "getloadavg", return_value=(0, 0, 0)),
              patch.object(timed, "quiet", return_value=None)):
            self.run_count(driver)
            self.run_timed(driver)
            timed_result = self.results
            self.results = self.root / "dry"
            with patch.object(timed, "quiet", side_effect=AssertionError("dry run checked the gate")):
                dry_summary = self.run_timed(driver, dry=True)
        self.assertEqual((dry_summary["quiet_wait_seconds"], dry_summary["quiet_waits"]), (0, 0))
        self.assertTrue(json.loads((self.results / "run.jsonl").read_text().splitlines()[0])["dry"])
        self.assertFalse((self.results / "timed.json").exists())
        self.assertEqual(json.loads((self.results / "timed-dry.json").read_text()),
                         json.loads((timed_result / "timed.json").read_text()))
        self.results = timed_result
        header, ordered, scheduled = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
        self.assertEqual(header["driver"], driver)
        self.assertEqual(ordered["inputs"]["checksum"], "0123456789abcdef")
        self.assertNotIn("checksum", scheduled["inputs"])
        for row, padded_delta, verdict in [(ordered, 100, "rise"), (scheduled, 0, "within")]:
            self.assertEqual(row["inputs"]["seed"], 12648430)
            self.assertEqual(row["instructions"]["base"]["mean"], 1500)
            self.assertEqual(row["instructions"]["deltas"], dict(short=0, padded=padded_delta))
            self.assertEqual(row["instructions"]["verdict"], verdict)
            self.assertFalse(row["layout"]["sensitive"])
            self.assertEqual(row["faults"]["tip"]["mean"], 2)
            result = json.loads((self.results / "timed.json").read_text())[row["unit"]]
            self.assertEqual((result["a6"], result["a7"], result["verdict"]), (2, 2, "block"))

    def test_count_twin_null_faults_then_timed_rerun_resume(self):
        self.witnesses()
        invoked = []
        counted = []
        real_run = subprocess.run
        base, tip = d37.SIDE_DIRS["base"], d37.SIDE_DIRS["tip"]

        def fixture(cmd, **kwargs):
            if cmd[0] != "taskset":
                return real_run(cmd, **kwargs)
            fx = Path(cmd[-1])
            (fx / "fixture.json").write_text(json.dumps(dict(cell=cmd[-3], master_seed=111)))

        def witness(cmd, **kwargs):
            binary = Path(cmd[cmd.index("--cell")-1])
            side, alignment = binary.parts[-3:-1]
            workers = int(cmd[cmd.index("--workers")+1])
            self.assertEqual(cmd[-2:], ["--carrier", "tower"])
            invoked.append((side, alignment, workers))
            sample = dict(cell="field/op/n1", workers=workers, calls=1)
            if "perf" in cmd:
                self.assertEqual(alignment, "a6")
                calls = int(cmd[cmd.index("--min-sample-ms")+1])
                if "-" * d37.LAYOUT_PAD in str(binary):
                    # The layout shift exceeds the bound even though the null is noisy.
                    ir = 1100 if len(counted) <= 6 else 2100
                else:
                    ir = 1000 if len(counted) < 4 else 2000
                    counted.append(ir)
                faults = 10 if workers == 1 or side == base else 15
                stats = cmd[cmd.index("-o")+1]
                stats.write_text(perf_count_text(ir * calls, faults * calls))
                sample["calls"] = calls
                return json.dumps(sample)
            self.assertEqual(cmd[0].name, "ccx1-bench-flock.sh")
            self.assertEqual(kwargs["env"]["GF2_CCX1_CPUS"], "6-11")
            sample["ns_per_call"] = 100
            if alignment == "a6" and side == tip:
                sample["ns_per_call"] = 102 if len(invoked) <= 10 else 104
                if len(invoked) in (2, 12):
                    sample["ns_per_call"] = 130
            return "clock: cpus=6-11 held=yes\n" + json.dumps(sample)

        def profile(args, unit, fx, side, out, pad):
            return dict(calls=[50, 60, 700, 800], exec=dict(argv_bytes=100 + pad, path_bytes=[30 + pad]))

        with (patch.dict(os.environ, GF2_CCX1_CPUS="6-11"),
              patch.object(subprocess, "run", fixture),
              patch.object(subprocess, "check_output", witness),
              patch.object(os, "getloadavg", return_value=(0, 0, 0)),
              patch.object(count, "callgrind", side_effect=profile) as cg):
            self.run_count()
            self.assertEqual(cg.call_count, 4)
            self.assertEqual([call.args[-1] for call in cg.call_args_list], [0, 0, d37.LAYOUT_PAD, d37.LAYOUT_PAD])
            header, twin, core = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
            self.assertEqual(header["windows_ms"][0], [200, 1000])
            self.assertEqual(header["sha256"], d37.fingerprints(self.arms))
            self.assertEqual(core["inputs"]["seed"], 111)
            self.assertEqual(twin["source"], "callgrind")
            self.assertEqual(core["source"], twin["unit"])
            self.assertEqual(core["instructions"]["verdict"], "within")
            self.assertEqual(core["instructions"]["deltas"], dict(short=0, padded=0))
            self.assertEqual(core["faults"]["verdict"], "rise")
            invoked.clear()
            with patch.object(timed, "quiet", return_value=None):
                self.run_count()
                self.run_timed()
                self.run_timed()
            self.assertEqual(len(invoked), 30)
            run_rows = [json.loads(line) for line in (self.results / "run.jsonl").read_text().splitlines()]
            config, first, final, relink = [row for row in run_rows if row.get("event") is None]
            self.assertEqual(config["sample_ms"], 500)
            self.assertTrue(first["undecided"])
            self.assertFalse(final["undecided"])
            self.assertEqual(relink["alignment"], 7)
            result = json.loads((self.results / "timed.json").read_text())[core["unit"]]
            self.assertEqual(result["verdict"], "placement")
            self.assertEqual(result["a6"], 1.04)
            self.assertEqual(result["a7"], 1)

    def test_equal_exec_strings_and_layout_sensitive_count(self):
        self.witnesses()
        argvs = []
        real_run = subprocess.run

        def fixture(cmd, **kwargs):
            if cmd[0] != "taskset":
                return real_run(cmd, **kwargs)
            (Path(cmd[-1]) / "fixture.json").write_text(json.dumps(dict(cell=cmd[-3], master_seed=7)))

        def witness(cmd, **kwargs):
            argv = cmd[cmd.index("--")+1:]
            argvs.append((argv, kwargs["env"], kwargs.get("cwd")))
            calls = int(argv[argv.index("--min-sample-ms")+1])
            workers = int(argv[argv.index("--workers")+1])
            padded = "-" * d37.LAYOUT_PAD in str(argv[0])
            tip = d37.SIDE_DIRS["tip"] in Path(argv[0]).parts
            ir = (12_000 if padded else 10_000) + (padded_delta if padded else 10) * tip
            cmd[cmd.index("-o")+1].write_text(perf_count_text(ir * calls, calls))
            return json.dumps(dict(cell="field/op/n1", workers=workers, calls=calls))

        logs = []
        for name, padded_delta in [("c", 5), ("much-longer-count-directory", 5), ("rise", 240)]:
            self.counts = self.root / name
            with (patch.object(subprocess, "run", fixture),
                  patch.object(subprocess, "check_output", witness),
                  patch.object(os, "getloadavg", return_value=(0, 0, 0)),
                  patch.object(count, "callgrind") as cg):
                self.run_count()
            self.assertEqual(cg.call_count, 0)
            logs.append([json.loads(line) for line in (self.counts / "run.jsonl").read_text().splitlines()])
        # The arms, the null and the layout null run in one environment and
        # working directory; per window, the arms and the null have argv of one
        # byte length and the layout null is longer by the pad on three paths.
        envs = {}
        for argv, env, _ in argvs:
            workers = argv[argv.index("--workers")+1]
            self.assertEqual(env["RAYON_NUM_THREADS"], workers)
            envs.setdefault(workers, set()).add(json.dumps(env, sort_keys=True))
        self.assertEqual({w: len(e) for w, e in envs.items()}, {"1": 1, "6": 1})
        self.assertEqual({cwd for _, _, cwd in argvs}, {None})
        lengths = {}
        for argv, _, _ in argvs:
            self.assertTrue(str(argv[0]).startswith("/tmp/d37-"), argv)
            padded = "-" * d37.LAYOUT_PAD in str(argv[0])
            window = argv[argv.index("--min-sample-ms")+1]
            lengths.setdefault((padded, window), set()).add(
                sum(len(os.fsencode(str(a))) + 1 for a in argv))
        for (padded, window), size in lengths.items():
            self.assertEqual(len(size), 1, (padded, window, size))
            if padded:
                self.assertEqual(size, {min(lengths[False, window]) + 3 * d37.LAYOUT_PAD})
        for _, twin, core in logs[:2]:
            self.assertEqual(twin["layout"]["delta"], 2000)
            self.assertTrue(twin["layout"]["sensitive"])
            ir = twin["instructions"]
            self.assertEqual((ir["bound"], ir["length"], ir["deltas"], ir["delta"], ir["verdict"]),
                             (64, "short", dict(short=10, padded=5), 10, "within"))
            self.assertEqual(core["instructions"], ir)
            self.assertEqual(core["layout"], twin["layout"])
            self.assertEqual(core["source"], twin["unit"])
            for row in twin["repetitions"] + core["repetitions"]:
                for end in ("short", "long"):
                    window = str(row["base"][end]["size"])
                    for side, record in row.items():
                        if side == "load":
                            continue
                        padded = side in ("layout", "layout_tip")
                        self.assertEqual(record[end]["exec"]["argv_bytes"],
                                         min(lengths[padded, window]))
                        self.assertEqual(record[end]["exec"]["cwd"], os.getcwd())
        # The output directory's own length does not reach the witness.
        self.assertEqual(logs[0][1]["repetitions"][0]["base"]["long"]["exec"],
                         logs[1][1]["repetitions"][0]["base"]["long"]["exec"])
        self.units.write_text("")
        self.counts = self.root / "c"
        with patch.object(timed, "run_unit") as run_unit:
            self.run_timed(dry=True)
        run_unit.assert_not_called()
        self.assertEqual(json.loads((self.results / "timed-dry.json").read_text()), {})

        _, twin, _ = logs[0]
        self.units.write_text(twin["unit"] + "\n")
        self.results = self.root / "placement"
        with patch.object(timed, "run_unit", return_value=(1.02, 1)):
            self.run_timed(dry=True)
        results = json.loads((self.results / "timed-dry.json").read_text())
        result = results[twin["unit"]]
        self.assertEqual((result["count"], result["relative"], result["verdict"]),
                         ("within", 0.001, "placement"))

        self.units.write_text("")
        self.counts = self.root / "rise"
        _, twin, core = logs[-1]
        self.assertTrue(twin["layout"]["sensitive"])
        self.assertEqual(twin["instructions"]["deltas"], dict(short=10, padded=240))
        locations = self.root / "locations.json"
        locations.write_text(json.dumps({twin["unit"]: "kernel"}))
        for spread, expected in [(0.015, "block"), (0.03, "D-59")]:
            self.results = self.root / expected
            with patch.object(timed, "run_unit", return_value=(1 + spread, 1)) as run_unit:
                self.run_timed(dry=True, locations=locations)
            results = json.loads((self.results / "timed-dry.json").read_text())
            self.assertEqual(run_unit.call_count, 2)
            self.assertEqual(set(results), {twin["unit"], core["unit"]})
            for result in results.values():
                self.assertEqual((result["count"], result["relative"], result["verdict"]),
                                 ("rise", 0.02, expected))


def dense_release(source):
    """Use a retained arm directory or a focused release build's Cargo JSON output."""
    binaries = ({name: source / name for name in d37.Dense.binaries} if source.is_dir()
                else build.bench_artifacts(source))
    dense, gemm = (binaries[name] for name in d37.Dense.binaries)
    env = dict(os.environ, RAYON_NUM_THREADS="1")
    test = unittest.TestCase()

    def run(*cmd, status=0):
        result = subprocess.run(cmd, env=env, text=True, capture_output=True)
        test.assertEqual(result.returncode, status, (cmd, result.stderr))
        return result.stdout

    for binary in (dense, gemm):
        count.dump_symbol(binary)
    listing = [json.loads(line)["inputs"]
               for line in run(gemm, "--d37", "describe", "--list").splitlines()]
    field_ids = [line.split(":")[0] for line in run(gemm, "--list").splitlines()
                 if line and not line.startswith("gemm_rect/Gf2/")]
    test.assertEqual([x["selector"] for x in listing], [f"^{name}$" for name in field_ids])
    test.assertEqual(len(field_ids), len(set(field_ids)))
    for row in (DENSE_M31, DENSE_INVERSE,
                "fieldmatrix_gemm\t--test ^gemm_rect/Gf2m4_0x13/Gf2m4_0x13/64x64x64$\t"
                "Gf2mByte Gf2m4_0x13\t13428542715040001011\t12207273274375569134\tone-core\tsquare"):
        unit = d37.Dense.parse(row)
        for calls in ("describe", 0, 3):
            output = run(binaries[unit.harness], "--d37", str(calls), *unit.arguments.split())
            unit.sample(output, 1, calls)
    product = d37.Dense.parse(DENSE_M31)
    run(gemm, *product.arguments.split())
    for bad in ("^gemm/Fp_M31/Fp_M31/1", "^gemm/Fp_M31/Fp_M31/1$", ".*"):
        run(gemm, "--d37", "describe", "--test", bad, status=2)
    run(gemm, "--d37", "describe", *(product.arguments.split() * 2), status=2)
    args = "--dense-cell invert 7 1 --seed 15".split()
    run(dense, *args, status=3)
    run(dense, "--d37", "0", *args)
    run(dense, "--d37", "1", *args, status=3)
    run(dense, "--d37", "1", *args, "--seed", "2", status=2)
    run(dense, "--d37", "describe", "--dense-cell", "inv", *args[2:], status=2)
    for name in ("GF2_DENSE_COMPARE_GF256", "GF2_GF251_ROUTE_A", "GF2_GF251_ROUTE_C"):
        with patch.dict(env, {name: "1"}):
            run(dense, "--d37", "describe", *args, status=2)
            run(gemm, "--d37", "describe", *product.arguments.split(), status=2)
    print(f"Dense release checks passed on {len(field_ids)} field registrations and the dense CLI.")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--dense-release":
        dense_release(Path(sys.argv[2]))
    else:
        unittest.main()
