"""Self-test of the D-37 guard tools: python3 dev/scripts/d37_test.py, from the repository root."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import d37
import d37_build as build
import d37_count as count
import d37_timed as timed
import timed_build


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

    def test_historical_fault_recovery_keeps_the_exact_one_page_bound(self):
        def slope(total):
            return dict(short={"calls": 1, count.FAULT: 0},
                        long={"calls": 4, count.FAULT: total}, **{count.FAULT: total / 3})

        rep = dict(base=slope(4), tip=slope(7), layout=slope(4), layout_tip=slope(7))
        record = dict(unit="field/op/n1 one-core", repetitions=[rep, rep])
        recovered = count.count_records([record], 2)[record["unit"]]
        self.assertEqual(recovered["faults"]["verdict"], "within")

    def test_fault_instability_selects_overlapping_ranges(self):
        readings = count.faults([1000, 2000], [1000, 2000])
        self.assertEqual(readings["verdict"], "within")
        self.assertTrue(readings["overlap"])
        self.assertTrue(readings["unstable"])
        unit = d37.GfpnCompare.parse("field/op/n1 one-core")
        records = {unit.key: dict(instructions=dict(verdict="within"),
                                  fault_layouts=dict(short=readings, padded=readings))}
        self.assertEqual(timed.select_units([], records, d37.DEFAULT_DRIVER), [unit])

    def test_timed_selection_keeps_the_fixed_sample_and_all_rises(self):
        sample = d37.GfpnCompare.parse("sample/op/n1 one-core")
        units = [d37.GfpnCompare.parse(f"{name}/op/n1 one-core")
                 for name in ("ir-rise", "fault-rise", "fall", "within")]
        records = {unit.key: dict(instructions=dict(verdict=ir, relative=dict(short=0.01, padded=0)),
                                  fault_layouts={length: dict(verdict=fault, unstable=False)
                                                 for length in ("short", "padded")})
                   for unit, ir, fault in zip(units, ("rise", "within", "fall", "within"),
                                              ("within", "rise", "within", "within"))}
        missing = d37.GfpnCompare.parse("missing/op/n1 one-core")
        records[missing.key] = dict(instructions=dict(verdict="within"),
                                    faults=dict(verdict="rise", unstable=True))
        complete = {key: row for key, row in records.items() if key != missing.key}
        self.assertEqual(timed.select_units([sample, units[0]], complete, d37.DEFAULT_DRIVER),
                         [sample, *units[:2]])
        with (contextlib.redirect_stderr(io.StringIO()) as stderr,
              self.assertRaisesRegex(ValueError, "fill-missing-faults")):
            timed.select_units([sample, units[0]], records, d37.DEFAULT_DRIVER)
        self.assertIn('"missing_fault_layouts": ["short", "padded"]', stderr.getvalue())

    def floor_record(self, short, padded, verdict="rise", fault=None, **extra):
        fault = fault or dict(verdict="within", unstable=False)
        return dict(instructions=dict(verdict=verdict, relative=dict(short=short, padded=padded)),
                    fault_layouts=dict(short=fault, padded=fault), **extra)

    def test_count_rise_selects_from_the_larger_relative_delta_at_one_tenth_percent(self):
        unit = d37.GfpnCompare.parse("field/op/n1 one-core")
        for short, padded, selected in [(0.000999, 0.0005, False), (0.001, 0, True),
                                        (0.0005, 0.001, True), (0.0005, 0.002, True),
                                        (0.0001, 0.0009, False)]:
            with self.subTest(short=short, padded=padded):
                records = {unit.key: self.floor_record(short, padded)}
                self.assertEqual(timed.select_units([], records, d37.DEFAULT_DRIVER),
                                 [unit] if selected else [])

    def test_sub_threshold_rise_selects_through_the_other_paths(self):
        unit = d37.GfpnCompare.parse("field/op/n1 one-core")
        for name, record in {
                "fault rise": self.floor_record(0.0001, 0.0001,
                                                fault=dict(verdict="rise", unstable=False)),
                "fault unstable": self.floor_record(0.0001, 0.0001,
                                                    fault=dict(verdict="within", unstable=True)),
                "noisy count": self.floor_record(0.0001, 0.0001, verdict="noisy"),
        }.items():
            with self.subTest(name):
                self.assertEqual(timed.select_units([], {unit.key: record}, d37.DEFAULT_DRIVER),
                                 [unit])
        with self.subTest("fixed sample"):
            records = {unit.key: self.floor_record(0.0001, 0.0001)}
            self.assertEqual(timed.select_units([unit], records, d37.DEFAULT_DRIVER), [unit])

    def test_sub_threshold_rise_selects_through_a_noisy_twin(self):
        one = d37.GfpnCompare.parse("field/op/n1 one-core")
        many = d37.GfpnCompare.parse("field/op/n1 core-set")
        self.assertEqual(many.twin, one)
        records = {one.key: self.floor_record(0.0001, 0.0001, null_spread=100,
                                              perf=dict(bound=64)),
                   many.key: self.floor_record(0.0001, 0.0001)}
        records[one.key]["instructions"]["verdict"] = "within"
        selected = timed.select_units([], records, d37.DEFAULT_DRIVER)
        self.assertEqual([u.key for u in selected], [one.key, many.key])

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
                counts = {u.key: dict(fixture=None, inputs={}, instructions=ir, faults=faults,
                                      fault_layouts=dict(short=faults, padded=faults))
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

    def test_d63_requires_both_layouts_and_reports_instability(self):
        unit = d37.GfpnCompare.parse("field/op/n1 one-core")
        within = count.faults([10, 10], [10, 10])
        fall = count.faults([10, 10], [8, 8])
        rise = count.faults([10, 10], [12, 12])
        unstable = count.faults([205, 0], [1, 0])
        ir = dict(verdict="fall", relative=dict(short=-0.1), length="short")
        for layouts, missing, verdict, is_unstable in [
                ({}, ["short", "padded"], "block", False),
                (dict(short=fall), ["padded"], "block", False),
                (dict(padded=unstable), ["short"], "block", True),
                (dict(short=fall, padded=rise), [], "block", False),
                (dict(short=rise, padded=fall), [], "block", False),
                (dict(short=within, padded=unstable), [], "D-63", True)]:
            with self.subTest(layouts=layouts):
                record = dict(instructions=ir, faults=within, fault_layouts=layouts)
                with (contextlib.redirect_stdout(io.StringIO()),
                      patch.object(timed, "run_unit", return_value=(1, 1.02))):
                    result = timed.time_units(SimpleNamespace(units=[unit]), None,
                                              {unit.key: record}, {}, None, [])[unit.key]
                self.assertEqual(result["verdict"], verdict)
                self.assertEqual(result["unstable"], is_unstable)
                self.assertEqual(result["fault_evidence"], "incomplete" if missing else "complete")
                self.assertEqual(result["missing_fault_layouts"], missing)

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
TRTRI_OPERATIONS = ("trtri-upper", "trtri-lower")
TRTRI_FIELDS = {"7": "Fp<7>", "2147483647": "Fp<2147483647>", "0x11d": "Gf2mWide<1,Poly11d>"}
WRONG_INVERSE = 4  # The driver's exit status.
KIND_ORDER = 12  # Both inversions are nonsingular there at seed 1.
# This revision's triangular inverse reads the opposite triangle.
FAULTY_INVERSE_BASE = "6b1486aa95f1005880ae0d8b551aec98a9e5a3a5"
PRODUCT_SALT = 0x1111_1111_1111_1111
RHS_SALT = 0xDEAD_BEEF_CAFE_BABE


def dense_row(operation, field, carrier, order, seed=1, salt=None):
    second = "-" if salt is None else seed ^ salt
    return (f"fieldmatrix_dense\t--dense-cell {operation} {field} {order} --seed {seed}\t"
            f"{carrier}\t{seed}\t{second}\tone-core\tuniform")


RUNTIME = "runtime-0x11d", "Gf2mField<0x11d>"
RUNTIME_16 = "runtime-0x1002d", "Gf2mField<0x1002d>"
RUNTIME_PAIR = "runtime-0x11d-pair", "Gf2mField<0x11d> pair"
RUNTIME_MIXED = "runtime-0x11d-mixed", "Gf2mField<0x11d> mixed"
BYTE = "byte-0x11d", "Gf2mByte<Poly11d>"
# Triangular, runtime, byte and lazy-expression cells of the integrated guard.
DENSE_OPERATIONS = [
    *(dense_row(op, field, carrier, n) for op in TRTRI_OPERATIONS
      for field, carrier in TRTRI_FIELDS.items() for n in (64, 256)),
    dense_row("invert", "7", "Fp<7>", 12),
    dense_row("invert", "0x11d", TRTRI_FIELDS["0x11d"], 12),
    *(dense_row(op, *RUNTIME, n, salt=PRODUCT_SALT)
      for op in ("trsm-upper", "trmm-upper", "trtrm") for n in (16, 64)),
    *(dense_row(op, *RUNTIME, n, salt=PRODUCT_SALT) for op in ("dot", "axpy") for n in (64, 4096)),
    *(dense_row(op, *RUNTIME, 256, salt=PRODUCT_SALT) for op in ("poly-mul", "poly-divrem")),
    dense_row("poly-mul", *BYTE, 256, salt=PRODUCT_SALT),
    dense_row("inverse", *BYTE, 4096),
    *(dense_row(op, *BYTE, n) for op in ("pluq", "rref") for n in (64, 256)),
    *(dense_row("solve", *BYTE, n, salt=RHS_SALT) for n in (64, 256)),
    *(dense_row(op, field, carrier, 64, salt=PRODUCT_SALT)
      for op in ("mul-add", "add-mul", "combine") for field, carrier in (("7", "Fp<7>"), RUNTIME)),
]
# Short operations on runtime fields, where the operand policy checks weigh
# most. None runs in parallel, so each has a one-core unit only.
SHORT_OPERATIONS = [
    dense_row(op, *field, n, salt=None if op == "scale" else PRODUCT_SALT)
    for ops, orders in ((("scale", "simd-dot"), (1, 4, 256)), (("axpy", "dot"), (1, 256)),
                        (("fgemm",), (8,)),
                        (("sparse-tmatvec", "sparse-matvec", "sparse-matmul", "mat-add",
                          "mat-add-assign"), (8, 64)),
                        (("poly-add", "poly-mul"), (4, 8)), (("poly-add", "poly-mul"), (1, 2)),
                        (("diag-update",), (8, 64)), (("trsm-lower-vec",), (8, 64)))
    for op in ops for field in (RUNTIME, RUNTIME_16) for n in orders]
# The operands come from two separately constructed equal fields.
PAIR_OPERATIONS = [
    dense_row(op, *RUNTIME_PAIR, n, salt=PRODUCT_SALT)
    for ops, orders in ((("dot", "simd-dot", "axpy"), (4, 256)),
                        (("mat-add-assign", "sparse-matvec"), (64,)), (("fgemm",), (8,)))
    for op in ops for n in orders]
# Prime-field operations of the dense layer, at the default routes.
PRIME_OPERATIONS = [
    *(dense_row(op, p, f"Fp<{p}>", 256) for op in ("charpoly", "minpoly") for p in ("7", "251")),
    *(dense_row(op, p, f"Fp<{p}>", 256, salt=salt)
      for op, salt in (("solve", RHS_SALT), ("trsm-upper", PRODUCT_SALT)) for p in ("251", "65521")),
    *(dense_row("minpoly-low", p, f"Fp<{p}>", 256, salt=PRODUCT_SALT) for p in ("7", "251")),
    *(dense_row("matvec", p, f"Fp<{p}>", n, salt=PRODUCT_SALT) for p in ("7", "251") for n in (64, 1024)),
]
M31 = "2147483647", "Fp<2147483647>"
TILE_OPERATIONS = [
    dense_row(op, *M31, shape, salt=PRODUCT_SALT)
    for op, shapes in (("gemm-axpy", ("65x64x129", "2048x256x2048")),
                       ("gemm-into-view", ("65x64x129", "2048x256x2048", "128x1024x512", "1024x64x1024")))
    for shape in shapes]
# A pool hand-over exceeds the serial time of the thin operator shapes.
BIT_OPERATIONS = [
    # Byte squares that multiply binary matrices in their bit-sliced (degree 8,
    # beyond half the L2 cache per block) and CRT (degree 5) leaves.
    dense_row("fgemm", *BYTE, 2048, salt=PRODUCT_SALT),
    dense_row("fgemm", "byte-0x25", "Gf2mByte<0x25>", 1024, salt=PRODUCT_SALT),
    *(dense_row("operator", "2", "BitMatrix", shape, salt=PRODUCT_SALT)
      for shape in ("128x8x64", "1024x8x64", "1024x64x1024", 256, 1024, 2048)),
    *(dense_row(op, "2", "BitMatrix", n) for op in ("charpoly", "minpoly") for n in (256, 1024)),
    dense_row("syndrome", "2", "LinearBlockCode", "512x1024x1", salt=PRODUCT_SALT).replace(
        "fieldmatrix_dense", "linear_codes"),
]
# Eliminations of operands whose entries each carry a field handle.
RUNTIME_ELIMINATIONS = [
    dense_row(op, *field, n, salt=RHS_SALT if op == "solve" else None)
    for op in ("pluq", "rref", "invert", "solve") for field in (RUNTIME, RUNTIME_16) for n in (64, 128, 256)]
# Sparse products over the compile-time quotients of the comparison grid.
QUOTIENT_OPERATIONS = [
    dense_row(op, f"quotient-{p * p}", f"ConstQuotient<Fp<{p}>,{modulus}>", shape.format(n), salt=PRODUCT_SALT)
    for op, shape in (("sparse-matvec", "{0}"), ("sparse-matmat", "{0}x{0}x8"))
    for p, modulus in ((7, "[3,6]"), (31, "[3,29]")) for n in (16, 64, 1024)]
QUOTIENT_OPERATIONS += [row.replace("one-core", "core-set") for row in QUOTIENT_OPERATIONS]
QUOTIENT_OPERATIONS += [dense_row("sparse-matmul", "quotient-961", "ConstQuotient<Fp<31>,[3,29]>", 16, salt=PRODUCT_SALT)]
BYTE_SOLVES = [dense_row("trsm-upper", *BYTE, shape, salt=PRODUCT_SALT) for shape in ("8x8x64", 64)]
# Eliminations over runtime quotients by x^2 + 1.
RUNTIME_QUOTIENTS = [
    dense_row(op, f"runtime-{p * p}", f"QuotientField<Fp<{p}>,[1,0]>", n, salt=salt)
    for op, orders, salt in (("sparse-rref", (16, 64, 256), None), ("ple-solve", (8, 16, 64), RHS_SALT))
    for p in (7, 31) for n in orders]
# Eliminations and polynomials over primes that no list above holds.
PRIME_ELIMINATIONS = [
    dense_row(op, p, f"Fp<{p}>", n).replace("one-core", budget)
    for op, p, orders in (
        ("sparse-rref", "7", (256,)), ("sparse-rref", "65521", (16, 256)), ("sparse-rref", "2147483647", (256,)),
        ("sparse-rref-six", "7", (256,)), ("sparse-rref-six", "65521", (256,)), ("sparse-rref-six", "2147483647", (256,)),
        ("minpoly", "7", (16, 64)), ("minpoly", "65521", (16, 64, 256)), ("minpoly", "2147483647", (16, 64, 256)),
        ("charpoly", "7", (16, 64)), ("charpoly", "65521", (16, 64, 256)), ("charpoly", "2147483647", (16, 64, 256)))
    for n in orders for budget in ("one-core", "core-set")]
# Single cells over fields that the lists above do not pair with the operation.
SINGLE_CELLS = [
    dense_row(op, *field, shape, salt=RHS_SALT if op == "solve" else PRODUCT_SALT).replace("one-core", budget)
    for op, field, shapes, budgets in (
        ("trtrm", M31, (64,), ("one-core",)),
        ("solve", M31, (64, 256), ("one-core",)),
        ("trsm-upper", M31, (64, "128x128x64", "1024x1024x64"), ("one-core",)),
        ("trsm-upper", ("65521", "Fp<65521>"), (64, "128x128x64", "1024x1024x64"), ("one-core",)),
        ("sparse-matmat", RUNTIME, ("64x64x64", "256x256x256"), ("one-core",)),
        ("sparse-matmat", BYTE, ("64x64x64",), ("one-core",)),
        ("trans-mul", BYTE, (64,), ("one-core",)),
        ("sparse-matvec", RUNTIME_MIXED, (64, 256), ("one-core", "core-set")))
    for shape in shapes for budget in budgets]
UNIT_ROWS = (DENSE_OPERATIONS + SHORT_OPERATIONS + PAIR_OPERATIONS + PRIME_OPERATIONS
             + TILE_OPERATIONS + BIT_OPERATIONS + RUNTIME_ELIMINATIONS + QUOTIENT_OPERATIONS
             + BYTE_SOLVES + RUNTIME_QUOTIENTS + PRIME_ELIMINATIONS + SINGLE_CELLS)


def cargo_messages(paths, features=("bench-seed", "rand"), kernels=(), coding=()):
    """The JSON lines of a build that links gf2-core, its kernels and gf2-coding with these features."""
    units = [dict(reason="compiler-artifact", target=dict(name=name), features=list(enabled),
                  executable=None)
             for name, enabled in (("gf2_core", features), ("gf2_kernels_simd", kernels),
                                   ("gf2_coding", coding))]
    return "\n".join(map(json.dumps, [*units, *(
        dict(reason="compiler-artifact", target=dict(name=Path(path).name), features=[],
             executable=str(path)) for path in paths)]))


ARM_NAMES = [d37.arm_name(side, alignment) for side in d37.SIDES for alignment in d37.ALIGNMENTS]
FEATURE_FIELDS = ("gf2_core_features", "gf2_kernels_simd_features", "gf2_coding_features")
NO_POOL = "built without `parallel`, so it has no pool"


def forget_features(arms, *logs):
    """Leave the arms' build record and the logs' headers as tools without the feature fields did."""
    record = json.loads((arms / "build.json").read_text())
    for field in FEATURE_FIELDS:
        record.pop(field, None)
    (arms / "build.json").write_text(json.dumps(record))
    for log in logs:
        header, *rows = log.read_text().splitlines()
        header = json.loads(header)
        for field in (*FEATURE_FIELDS, "calling_thread"):
            header.pop(field, None)
        log.write_text("\n".join((json.dumps(header), *rows)) + "\n")


def build_record(arms, driver, **changes):
    record = dict(driver=driver, sha256=d37.fingerprints(arms, driver),
                  comparison_status={"6": 0, "7": 0},
                  gf2_core_features={name: [["bench-seed", "rand"]] for name in ARM_NAMES},
                  gf2_kernels_simd_features={name: [[]] for name in ARM_NAMES},
                  gf2_coding_features={name: [] for name in ARM_NAMES})
    (arms / "build.json").write_text(json.dumps(dict(record, **changes)))


# The manifests and module gate of a revision without the `bench-seed` feature.
BASELINE = {
    "crates/gf2-core/Cargo.toml": """[package]
name = "gf2-core"

[dependencies]
gf2-kernels-simd = { path = "../gf2-kernels-simd" }

[dev-dependencies]
gf2-core = { path = ".", default-features = false, features = ["rand", "io", "test-support"] }
gf2-kernels-simd = { path = "../gf2-kernels-simd", features = ["test-support"] }

[features]
rand = ["dep:rand"]
test-support = ["rand", "dep:proptest"]

[[bench]]
name = "gemm_structural_choices"
required-features = ["rand", "test-support"]
""",
    "crates/gf2-core/src/lib.rs": """pub mod rng;

#[cfg(any(test, feature = "test-support"))]
pub mod bench_seed;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
""",
    "experiments/gfpn-compare/Cargo.toml": """[dependencies]
gf2-core = { path = "../../crates/gf2-core", features = ["parallel", "test-support"] }

[build-dependencies]
gf2-core = { path = "../../crates/gf2-core", default-features = false }
""",
    "crates/gf2-coding/Cargo.toml": """[dependencies]
gf2-core = { path = "../gf2-core", default-features = false, features = ["rand", "io"] }

[dev-dependencies]
gf2-core = { path = "../gf2-core", default-features = false, features = ["rand", "io", "test-support"] }
gf2-kernels-simd = { path = "../gf2-kernels-simd", features = ["test-support"] }
gf2-coding = { path = ".", default-features = false, features = ["test-support"] }

[features]
test-support = ["gf2-kernels-simd/test-support"]
""",
}


class TimedSources(unittest.TestCase):
    def edited(self, sources):
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in sources.items():
                path = Path(tmp) / name
                path.parent.mkdir(parents=True)
                path.write_text(text)
            build.drop_test_support(Path(tmp))
            return {name: (Path(tmp) / name).read_text() for name in sources}

    def test_every_arm_builds_the_generator_without_test_support(self):
        current = {name: (d37.ROOT / name).read_text() for name in build.TIMED_SOURCES}
        self.assertEqual(BASELINE.keys(), current.keys())
        core, library, gfpn, coding = BASELINE
        for sources in (BASELINE, current):
            edited = self.edited(sources)
            before, after = tomllib.loads(sources[core]), tomllib.loads(edited[core])
            self.assertEqual(after["dev-dependencies"]["gf2-core"]["features"],
                             ["rand", "io", "bench-seed"])
            self.assertNotIn("features", after["dev-dependencies"]["gf2-kernels-simd"])
            self.assertEqual(after["features"].pop("bench-seed"), ["rand"])
            before["features"].pop("bench-seed", None)
            for table in ("dependencies", "features", "bench"):
                self.assertEqual(after[table], before[table])
            self.assertEqual(tomllib.loads(edited[gfpn])["dependencies"]["gf2-core"]["features"],
                             ["parallel", "bench-seed"])
            before, after = tomllib.loads(sources[coding]), tomllib.loads(edited[coding])
            for table in ("dependencies", "features"):
                self.assertEqual(after[table], before[table])
            self.assertFalse([name for name, table in after["dev-dependencies"].items()
                              if "test-support" in str(table)])
            # The one library line that differs is the gate of the generator.
            lines = [pair for pair in zip(sources[library].splitlines(),
                                          edited[library].splitlines(), strict=True)
                     if pair[0] != pair[1]]
            gate = '#[cfg(any(test, feature = "{}"))]'
            self.assertEqual(lines, [(gate.format("test-support"), gate.format("bench-seed"))]
                             if sources is BASELINE else [])
            self.assertIn(gate.format("bench-seed") + "\npub mod bench_seed;", edited[library])

    def test_a_revision_without_gfpn_compare_gets_the_same_edits(self):
        _, _, gfpn, _ = BASELINE
        older = {name: text for name, text in BASELINE.items() if name != gfpn}
        edited = self.edited(BASELINE)
        del edited[gfpn]
        self.assertEqual(self.edited(older), edited)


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
        build_record(self.arms, "gfpn-compare")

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
                    invoke.return_value.stdout = cargo_messages(
                        release / name for name in d37.GfpnCompare.binaries)
                    flags, features = build.build(self.arms, side, checkout, target, alignment, {})
                self.assertEqual(features, dict(gf2_core_features=[["bench-seed", "rand"]],
                                                gf2_kernels_simd_features=[[]], gf2_coding_features=[[]]))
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
        # A comparator that crashes in Python also exits 1, without a report.
        script.write_text("raise SystemExit(1)\n")
        with self.assertRaises(subprocess.CalledProcessError):
            build.compare(script, self.arms, 6)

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
        self.units.write_text("a core-set-runtime\na one-core-runtime")
        core, one = d37.units(self.units)
        self.assertEqual(core.twin, one)
        for unit in (core, one):
            self.assertEqual(unit.command(Path("arm"), "fx", "out", 1, 1)[-2:],
                             ["--carrier", "runtime"])
        self.assertNotIn("--carrier", a.command(Path("arm"), "fx", "out", 1, 1))
        for budget in ("runtime", "one-core-flat", "core-set-", "one-core-runtime-tower"):
            with self.subTest(budget=budget), self.assertRaises(ValueError):
                d37.GfpnCompare.parse(f"a {budget}")
        self.witnesses()
        (d37.arm_path(self.arms, "tip", 6) / d37.ARM).write_text("replacement")
        with self.assertRaisesRegex(ValueError, "digests"):
            self.run_count()

    def test_guard_offgrid_list_extends_the_default(self):
        folder = d37.ROOT / "experiments/gfpn-compare"
        default, guard = (json.loads((folder / name).read_text())
                          for name in ("offgrid.json", "offgrid-guard.json"))
        self.assertEqual(guard[:len(default)], default)
        self.assertEqual([(field["p"], len(field["modulus"]) - 1) for field in guard[len(default):]],
                         [(2, 4), (2, 7), (2, 8)])

    def test_timed_logs_sample_times(self):
        class FakeClock:
            epoch = 1_700_000_000
            elapsed = 0

            def time(self):
                return self.epoch + self.elapsed

        log = self.results / "run.jsonl"
        clock = FakeClock()
        calls = []

        def check_output(cmd, **kwargs):
            calls.append(cmd)
            return "{}\n"

        class Unit:
            key = "stub/unit"
            calling_thread = "main"

            def lane(self, args):
                return "3", 1

            def command(self, arm, fx, out, workers, size):
                return ["witness"]

            def sample(self, output, workers, size):
                return {"ns_per_call": 100, "inputs": {}}

            def timed(self, run, out):
                clock.elapsed += 0.25
                result = run(1, [])
                clock.elapsed += 0.25
                return result["ns_per_call"]

        self.results.mkdir()
        args = SimpleNamespace(dry=False, cpu=3, arms=self.arms, out=self.results,
                               view=lambda path: path)
        with patch.object(subprocess, "check_output", side_effect=check_output):
            result = timed.measure(args, Path("/launcher"), Unit(), None, {}, 6,
                                   ["base", "tip"] * 5, log, clock=clock)

        samples = list(map(json.loads, log.read_text().splitlines()))
        self.assertEqual(samples[0]["started_at"], "2023-11-14T22:13:20.000Z")
        self.assertEqual(samples[0]["ended_at"], "2023-11-14T22:13:20.500Z")
        self.assertEqual([sample["side"] for sample in samples], ["base", "tip"] * 5)
        self.assertTrue(all(sample["event"] == "sample" for sample in samples))
        self.assertTrue(all(sample["status"] == "accepted" for sample in samples))
        self.assertTrue(all(row["calling_thread"] == "main" for row in (*samples, result)))
        self.assertEqual(result["base_ns"], [100] * 5)
        self.assertEqual(calls, [[Path("/launcher"), "witness"]] * 10)

    def run_count(self, driver="gfpn-compare", *extra):
        argv = ["count", self.arms, self.units, self.counts, "--cpu", "3",
                "--paired-callgrind", "2", "--driver", driver, *extra]
        with patch.object(sys, "argv", list(map(str, argv))):
            count.main()

    def run_timed(self, driver="gfpn-compare", dry=False, locations=None, resolve=False):
        argv = ["timed", self.arms, self.units, self.results, "--counts", self.counts,
                "--driver", driver, *(["--cpu", "3", "--dry"] if dry else [])]
        if resolve:
            argv.append("--resolve-splits")
        if locations is not None:
            argv.extend(["--locations", locations])
        with (patch.object(sys, "argv", list(map(str, argv))),
              contextlib.redirect_stderr(io.StringIO()) as error):
            timed.main()
        return error.getvalue()

    def test_dense_exact_units(self):
        self.units.write_text(DENSE_HEADER + "\n" + DENSE_INVERSE + "\n" + DENSE_M31)
        inverse, product = d37.units(self.units, "dense")
        self.assertEqual(inverse.key, DENSE_INVERSE)
        self.assertEqual(product.twin.key, DENSE_M31.replace("core-set", "one-core"))
        for bad in (DENSE_M31.replace("16$", "1.*$"), DENSE_M31.replace("16$", "16"),
                    DENSE_M31.replace("core-set", "one-core-tower"),
                    DENSE_INVERSE.replace("--seed", "--seed 2 --seed"),
                    DENSE_INVERSE.replace("invert", "Invert"), DENSE_M31 + "\n" + DENSE_M31,
                    DENSE_M31 + "\n" + DENSE_M31.replace("square", "duplicate"),
                    DENSE_INVERSE + "\n" + DENSE_INVERSE.replace("30", "31").replace(
                        "one-core", "core-set")):
            self.units.write_text(bad)
            with self.subTest(row=bad), self.assertRaises(ValueError):
                d37.units(self.units, "dense")

    def test_dense_guard_rows_parse(self):
        self.units.write_text("\n".join(UNIT_ROWS))
        units = d37.units(self.units, "dense")
        self.assertEqual([u.key for u in units], UNIT_ROWS)
        shapes = {tuple(u.inputs["shape"]) for u in units}
        self.assertLessEqual({(65, 64, 129), (128, 8, 64), (512, 1024, 1), (256, 256, 256)}, shapes)
        for bad in ("65x64", "65x64x4097", "65x064x129", "65x64x129x1"):
            with self.subTest(shape=bad), self.assertRaises(ValueError):
                d37.Dense.parse(TILE_OPERATIONS[0].replace("65x64x129", bad))

    def test_arms_must_agree_on_every_digest(self):
        base = {"a": "1", "b": None, "c": "3"}
        compare_digests(base, {"a": "1", "b": "2", "c": "3"})
        for tip in ({"a": "1", "b": "2", "c": "4"}, {"a": "1", "b": "2"}):
            with self.subTest(tip=tip), self.assertRaises(AssertionError):
                compare_digests(base, tip)

    def test_wrong_inverse_passes_only_at_the_faulty_base(self):
        base, tip = (d37.arm_path(self.arms, side, 6) for side in d37.SIDES)
        self.arms.mkdir()
        for revision in (None, "0" * 40, FAULTY_INVERSE_BASE):
            if revision:
                (self.arms / "build.json").write_text(json.dumps(
                    dict(revisions=dict(base=revision, tip=FAULTY_INVERSE_BASE))))
            for source in (base, tip):
                check_inverse(source, "cell", 0)
                for status in (1, WRONG_INVERSE):
                    with self.subTest(revision=revision, source=source, status=status):
                        if (revision, source, status) == (FAULTY_INVERSE_BASE, base, WRONG_INVERSE):
                            check_inverse(source, "cell", status)
                        else:
                            with self.assertRaises(AssertionError):
                                check_inverse(source, "cell", status)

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
        build_record(self.arms, "dense")

    def test_dense_build_uses_cargo_artifacts(self):
        target = self.root / "target"
        target.mkdir()
        paths = [target / f"{name}-0123456789abcdef" for name in d37.Dense.binaries]
        for name, path in zip(d37.Dense.binaries, paths):
            path.write_text(name)
        self.assertEqual(build.locate(d37.Dense, paths), dict(zip(d37.Dense.binaries, paths)))
        for wrong in (paths[:1], paths * 2):
            with self.assertRaisesRegex(ValueError, "one executable"):
                build.locate(d37.Dense, wrong)

        def cargo(cmd, **kwargs):
            self.assertIn("--message-format=json-render-diagnostics", cmd)
            self.assertIn("parallel", cmd)
            self.assertEqual(cmd.count("--bench"), 3)
            return SimpleNamespace(stdout=cargo_messages(paths))

        with patch.object(subprocess, "run", cargo):
            for alignment in d37.ALIGNMENTS:
                for side in d37.SIDES:
                    build.build(self.arms, side, self.root, target, alignment, {}, "dense")
                    for name in d37.Dense.binaries:
                        self.assertEqual((d37.arm_path(self.arms, side, alignment) / name).read_text(),
                                         name)
        self.assertEqual(len(d37.fingerprints(self.arms, "dense")), 12)

    def test_an_arm_with_test_support_is_refused(self):
        for driver, witness in d37.DRIVERS.items():
            target = self.root / driver
            target.mkdir()
            paths = [target / name for name in witness.binaries]
            for path in paths:
                path.write_text("witness")
            # One unit without the feature does not excuse another.
            for crate, observing in (("gf2-core", dict(features=["test-support"])),
                                     ("gf2-kernels-simd", dict(kernels=["test-support"])),
                                     ("gf2-coding", dict(coding=["test-support"]))):
                messages = "\n".join((cargo_messages(paths), cargo_messages([], **observing)))
                arms = target / crate
                with (self.subTest(driver, crate=crate), patch.object(subprocess, "run") as invoke,
                      self.assertRaisesRegex(timed_build.RefusedBuild,
                                             f"{crate} was built with test-support")):
                    invoke.return_value.stdout = messages
                    build.build(arms, "base", self.root, target, 6, {}, driver)
                self.assertFalse(any(d37.arm_path(arms, "base", 6).glob(witness.binaries[0])))

    def test_only_recorded_readings_of_unchecked_arms_stay_usable(self):
        driver = "elimination_perfstat"
        self.units.write_text("rref 64 101")
        for side in d37.SIDES:
            for alignment in d37.ALIGNMENTS:
                dest = d37.arm_path(self.arms, side, alignment)
                dest.mkdir(parents=True)
                (dest / driver).write_text("witness")
        unit, = d37.units(self.units, driver)
        faults = dict(verdict="within", unstable=False)
        within = dict(verdict="within", relative=dict(short=0, padded=0), length="short")
        by_key = {unit.key: dict(inputs={}, fixture=None, instructions=within,
                                 fault_layouts=dict(short=faults, padded=faults))}
        old = {d37.arm_name(side, alignment): [["rand", "test-support"]]
               for side in d37.SIDES for alignment in d37.ALIGNMENTS}
        reading = dict(ratio=1, undecided=False)
        with (patch.object(d37.EliminationPerfstat, "check_modes"),
              patch.object(count, "count_records", return_value=by_key),
              patch.object(timed, "measure", return_value=reading) as measure):
            build_record(self.arms, driver)
            self.counts.mkdir()
            header = dict(driver=driver, sha256=d37.fingerprints(self.arms, driver), reps=2,
                          count_rule=d37.COUNT_RULE)
            (self.counts / "run.jsonl").write_text(json.dumps(header) + "\n")
            self.assertNotIn("warning", self.run_timed(driver))
            log = self.results / "run.jsonl"
            result, = json.loads((self.results / "timed.json").read_text()).values()
            self.assertEqual(result["calling_thread"], "main")
            self.assertEqual(result["calling_thread_reason"], NO_POOL)
            self.assertEqual(result["gf2_core_features"],
                             {name: [["bench-seed", "rand"]] for name in ARM_NAMES})
            self.assertEqual(result["gf2_kernels_simd_features"], {name: [[]] for name in ARM_NAMES})
            header, *rows = map(json.loads, log.read_text().splitlines())
            self.assertEqual(header["gf2_core_features"][d37.arm_name("tip", 7)],
                             [["bench-seed", "rand"]])
            self.assertEqual(header["calling_thread"], "main")
            # A journal from before both fields, on arms whose record has neither.
            del header["calling_thread"]
            for field in FEATURE_FIELDS:
                del header[field]
            log.write_text("\n".join(map(json.dumps, (header, *rows))) + "\n")
            kernels = {name: [["test-support"]] for name in ARM_NAMES}
            # The records with an empty field are those of tools that did not check that crate.
            for changes in (dict(gf2_core_features={}), dict(gf2_core_features=old),
                            dict(gf2_kernels_simd_features=kernels),
                            dict(gf2_kernels_simd_features={}),
                            dict(gf2_coding_features=kernels), dict(gf2_coding_features={})):
                with self.subTest(changes=changes):
                    build_record(self.arms, driver, **changes)
                    fresh = self.root / "fresh"
                    for name, run in (("counts", self.run_count), ("results", self.run_timed)):
                        with (patch.object(self, name, fresh),
                              self.assertRaises(timed_build.RefusedBuild)):
                            run(driver)
                        self.assertFalse(fresh.exists())
            build_record(self.arms, driver)
            forget_features(self.arms)
            measured = measure.call_count
            warning = self.run_timed(driver)
            self.assertEqual(measure.call_count, measured)
            result, = json.loads((self.results / "timed.json").read_text()).values()
            for field in (*FEATURE_FIELDS, "calling_thread"):
                self.assertEqual(result[field], "unrecorded")
                self.assertIn(field, warning)
            log.write_text("\n".join(map(json.dumps, (header, *rows[:-1]))) + "\n")
            with self.assertRaises(timed_build.RefusedBuild):
                self.run_timed(driver)
            self.assertEqual(measure.call_count, measured)

    def test_a_resumed_count_adds_nothing_from_unchecked_arms(self):
        self.witnesses()
        with self.gfpn_fault_witness(lambda *args: 10, []):
            self.run_count()
        log = self.counts / "run.jsonl"
        header, one, many = map(json.loads, log.read_text().splitlines())
        forget_features(self.arms, log)
        complete = log.read_bytes()
        unmeasured = dict(side_effect=AssertionError("measured"))
        with (patch.object(count, "slope", **unmeasured),
              patch.object(d37.GfpnCompare, "fixture", **unmeasured)):
            self.run_count()
            self.assertEqual(log.read_bytes(), complete)
            unfinished = b"".join(complete.splitlines(keepends=True)[:-1])
            log.write_bytes(unfinished)
            with self.assertRaises(timed_build.RefusedBuild):
                self.run_count()
            self.assertEqual(log.read_bytes(), unfinished)
            many.pop("fault_layouts")
            for rep in many["repetitions"]:
                del rep["layout"], rep["layout_tip"]
            header = json.loads(complete.splitlines()[0])
            log.write_text("".join(json.dumps(row) + "\n" for row in (header, one, many)))
            partial = log.read_bytes()
            with (contextlib.redirect_stderr(io.StringIO()),
                  self.assertRaises(timed_build.RefusedBuild)):
                self.run_count(d37.DEFAULT_DRIVER, "--fill-missing-faults")
            self.assertEqual(log.read_bytes(), partial)

    def test_a_resumed_preflight_probes_no_unchecked_arm(self):
        self.dense_witnesses()
        self.units.write_text(DENSE_M31.replace("core-set", "one-core"))
        unit = d37.Dense.parse(DENSE_M31)

        def describe(cmd, **kwargs):
            return json.dumps(dict(calls=0, elapsed_ns=0, after_first_ns=0, inputs=unit.inputs,
                                   timed_scope="operation", workers=int(kwargs["env"]["RAYON_NUM_THREADS"])))

        with patch.object(subprocess, "check_output", describe):
            self.run_count("dense", "--preflight-only")
        log = self.counts / "preflight.jsonl"
        forget_features(self.arms, log)
        complete = log.read_bytes()
        with patch.object(subprocess, "check_output", side_effect=AssertionError("probed")):
            self.run_count("dense", "--preflight-only")
            self.assertEqual(log.read_bytes(), complete)
            recorded = complete.splitlines(keepends=True)[0]
            log.write_bytes(recorded)
            with self.assertRaises(timed_build.RefusedBuild):
                self.run_count("dense", "--preflight-only")
        self.assertEqual(log.read_bytes(), recorded)

    def test_splits_of_unchecked_arms_are_not_resolved(self):
        self.witnesses()
        with self.gfpn_fault_witness(lambda *args: 10, []):
            self.run_count()
        forget_features(self.arms, self.counts / "run.jsonl")
        build_record(self.arms, "gfpn-compare")
        reading = dict(ratio=1, undecided=False)
        with patch.object(timed, "measure", return_value=reading):
            self.run_timed()
        forget_features(self.arms, self.results / "run.jsonl")
        # The timed header names the count log, which keeps its bytes here.
        with patch.object(timed, "resolve_splits", side_effect=AssertionError("resolved")):
            self.run_timed()
            with self.assertRaises(timed_build.RefusedBuild):
                self.run_timed(resolve=True)

    def run_build(self, comparison, revision="0" * 40):
        """d37_build.py with stand-in git, builds of one file per witness and `comparison`."""
        script = self.root / "compare.py"
        script.write_text("")
        features = dict(gf2_core_features=[["bench-seed"]], gf2_kernels_simd_features=[[]],
                        gf2_coding_features=[])

        def arm(arms, side, checkout, target, alignment, env, driver):
            dest = d37.arm_path(arms, side, alignment)
            dest.mkdir(parents=True)
            for name in d37.DRIVERS[driver].binaries:
                (dest / name).write_text(f"{side}-{alignment}")
            return "flags", features

        argv = ["build", "base", "tip", self.arms, "--asm-compare", script]
        with (patch.object(sys, "argv", list(map(str, argv))),
              contextlib.redirect_stderr(io.StringIO()),
              patch.object(subprocess, "run"),
              patch.object(subprocess, "check_output", return_value=revision + "\n"),
              patch.object(build, "drop_test_support"),
              patch.object(build, "build", arm),
              patch.object(build.repository_files, "repository_root"),
              patch.object(build, "compare", comparison)):
            build.main()

    def test_a_comparator_outside_a_work_tree_is_refused_before_the_builds(self):
        script = self.root / "tools" / "compare.py"
        script.parent.mkdir()
        script.write_text("")
        argv = ["build", "HEAD", "HEAD", self.arms, "--asm-compare", script]
        # Git does not look for the repository around this directory.
        with (patch.dict(os.environ, GIT_CEILING_DIRECTORIES=str(self.root)),
              patch.object(sys, "argv", list(map(str, argv))),
              contextlib.redirect_stderr(io.StringIO()) as error,
              patch.object(build, "build", side_effect=AssertionError("built")),
              self.assertRaises(SystemExit)):
            build.main()
        self.assertIn("lies in no git work tree", error.getvalue())
        self.assertFalse(self.arms.exists())

    def refused_comparison(self):
        def refuse(*args):
            raise subprocess.CalledProcessError(1, "compare")

        with self.assertRaises(subprocess.CalledProcessError):
            self.run_build(refuse)
        return json.loads((self.arms / "build.json").read_text())

    def test_a_refused_comparison_is_completed_by_the_same_build_command(self):
        record = self.refused_comparison()
        self.assertEqual(record["sha256"], d37.fingerprints(self.arms))
        self.assertEqual(set(record["gf2_kernels_simd_features"]), set(ARM_NAMES))
        self.assertNotIn("comparison_status", record)
        with self.assertRaisesRegex(ValueError, "no assembly comparison"):
            self.run_count()
        self.assertFalse(self.counts.exists())
        # The stand-in build fails on an existing arm, so this builds nothing.
        self.run_build(lambda *args: 1)
        done = json.loads((self.arms / "build.json").read_text())
        self.assertEqual(done, dict(record, comparison_status={"6": 1, "7": 1}))
        with self.assertRaises(FileExistsError):
            self.run_build(lambda *args: 1)

    def test_a_refused_comparison_is_not_completed_for_other_arms(self):
        self.refused_comparison()
        recorded = (self.arms / "build.json").read_bytes()
        compared = dict(side_effect=AssertionError("compared"))
        binary = d37.arm_path(self.arms, "tip", 7) / d37.ARM
        for revision, content in (("1" * 40, "tip-7"), ("0" * 40, "replacement")):
            binary.write_text(content)
            with self.subTest(content), patch.object(build, "compare_binary", **compared):
                with self.assertRaises(SystemExit):
                    self.run_build(build.compare, revision)
            self.assertEqual((self.arms / "build.json").read_bytes(), recorded)
        binary.write_text("tip-7")

        def replace(*args):
            binary.write_text("replacement")
            return 0

        with self.assertRaisesRegex(ValueError, "changed during the comparison"):
            self.run_build(replace)
        self.assertEqual((self.arms / "build.json").read_bytes(), recorded)

    def test_each_driver_names_and_selects_the_calling_thread(self):
        arm = Path("arm")
        gfpn = d37.GfpnCompare.parse("field/op/n1 one-core")
        dense = d37.Dense.parse(DENSE_M31)
        self.assertEqual((gfpn.calling_thread, dense.calling_thread), ("pool-worker", "main"))
        self.assertIn("--workers", gfpn.command(arm, "fx", "out", 1, 1))
        self.assertNotIn("--from-pool", dense.command(arm, None, None, 1, 1))
        main = gfpn._replace(calling_thread="main")
        pool = dense._replace(calling_thread="pool-worker")
        self.assertNotIn("--workers", main.command(arm, "fx", "out", 1, 1))
        self.assertEqual(pool.command(arm, None, None, 1, 3)[:4],
                         [arm / dense.harness, "--d37", "3", "--from-pool"])
        for unit, other in ((gfpn, main), (dense, pool)):
            self.assertEqual(unit.key, other.key)
            self.assertEqual(other.twin.calling_thread, other.calling_thread)
        reply = dict(cell="field/op/n1", workers=1, calls=1)
        product = dict(calls=1, workers=1, inputs=dense.inputs, elapsed_ns=120, after_first_ns=0,
                       timed_scope="operation")
        for unit, sample in ((gfpn, reply), (main, reply), (dense, product), (pool, product)):
            # A witness that does not report its thread follows its arguments.
            unit.sample(json.dumps(sample), 1, 1)
            for thread in ("main", "pool-worker"):
                text = json.dumps(dict(sample, calling_thread=thread))
                if thread == unit.calling_thread:
                    unit.sample(text, 1, 1)
                else:
                    with self.assertRaisesRegex(ValueError, "unexpected witness output"):
                        unit.sample(text, 1, 1)

    def test_calling_thread_is_one_choice_per_run(self):
        args = SimpleNamespace(driver="dense", calling_thread=None, units=[d37.Dense.parse(DENSE_M31)])
        d37.choose_thread(args)
        self.assertEqual(args.calling_thread, "main")
        args.calling_thread = "pool-worker"
        d37.choose_thread(args)
        self.assertEqual([u.calling_thread for u in args.units], ["pool-worker"])
        args = SimpleNamespace(driver="elimination_perfstat", calling_thread="pool-worker", units=[])
        with self.assertRaisesRegex(ValueError, "no thread pool"):
            d37.choose_thread(args)
        # The timed pass takes its verdict inputs from a count of the same calls.
        self.witnesses()
        self.units.write_text("")
        self.counts.mkdir()
        (self.counts / "run.jsonl").write_text(json.dumps(dict(
            driver="gfpn-compare", sha256=d37.fingerprints(self.arms), reps=2,
            count_rule=d37.COUNT_RULE)) + "\n")
        argv = ["timed", self.arms, self.units, self.results, "--counts", self.counts,
                "--calling-thread", "main"]
        with (patch.object(sys, "argv", list(map(str, argv))),
              contextlib.redirect_stderr(io.StringIO()) as error, self.assertRaises(SystemExit)):
            timed.main()
        self.assertIn("counted from pool-worker", error.getvalue())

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
                return json.dumps(dict(calls=1, elapsed_ns=123, after_first_ns=0, inputs=unit.inputs,
                                       timed_scope="operation", workers=1))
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
                self.assertEqual(cmd[0].name, "bench-pin.sh")
                self.assertEqual(calls, 5)
                timings.append((exe.parent.name, tip, workers))
                elapsed *= 2 if tip and exe.parent.name == "a6" else 1
            self.assertEqual(seed, singular + 1)
            return json.dumps(dict(workers=workers, inputs=inputs, calls=calls,
                                            elapsed_ns=elapsed, after_first_ns=after_first,
                                            timed_scope="operation"))

        with (patch.dict(os.environ, GF2_CCX1_CPUS="6-11"),
              patch.object(subprocess, "check_output", witness)):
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
            self.assertFalse(profiles)
            self.run_timed("dense")
            self.run_timed("dense")
            unresolved = json.loads((self.results / "timed.json").read_text())
            self.assertEqual({r["verdict"] for r in unresolved.values()}, {"needs-callgrind"})
            self.assertFalse(profiles)
            self.run_timed("dense", resolve=True)
            self.run_timed("dense", resolve=True)
            rows = list(map(json.loads, (self.results / "run.jsonl").read_text().splitlines()))
            sample = next(r for r in rows if r.get("event") == "sample")
            self.assertEqual((sample["status"], sample["calls"], sample["elapsed_ns"]),
                             ("accepted", 5, 500_000_000))
            self.assertEqual(len(probes), 9)
            self.assertEqual(profiles, [(False, False), (True, False), (False, True), (True, True)])
            self.assertEqual(len(timings), 40)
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
        self.assertEqual(twin["source"], "perf")
        self.assertEqual((twin["null_spread"], twin["padded_null_spread"]), (0, 100))
        self.assertEqual(twin["perf"]["delta"], 0)
        exact, = [r for r in rows if r.get("event") == "callgrind"]
        self.assertEqual(exact["padded"]["upper"], 65)
        self.assertEqual(twin["instructions"]["verdict"], "noisy")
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
        self.assertEqual(results[core.key]["verdict"], "needs-location")

    def test_dense_mismatched_triplets_and_zero_call_difference(self):
        unit = d37.Dense.parse(DENSE_M31)
        valid = dict(calls=1, workers=1, inputs=unit.inputs, elapsed_ns=120, after_first_ns=0,
                     timed_scope="operation")
        for args in (dict(calls=0), dict(workers=2), dict(inputs=dict(unit.inputs, seed_b=1)),
                     dict(inputs=dict(unit.inputs, carrier="other")), dict(elapsed_ns=0),
                     dict(timed_scope="")):
            with self.assertRaises(ValueError):
                unit.sample(json.dumps(dict(valid, **args)), 1, 1)
        args = SimpleNamespace(cpu=3, view=lambda path, pad: path, arms=self.arms)
        with (patch.object(subprocess, "check_output", return_value=""),
              patch.object(d37.Dense, "sample", return_value=valid),
              patch.object(count, "perf_values", return_value={}),
              self.assertRaisesRegex(ValueError, "call-count difference")):
            (self.root / "perf.csv").touch()
            count.slope(args, unit.twin, None, "base", self.root, unit.windows[0])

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
        build_record(self.arms, driver)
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
                    invoke.return_value.stdout = cargo_messages([example])
                    build.build(self.arms, side, self.root, target, alignment, {}, driver)
                self.assertEqual(invoke.call_args.args[0][-4:],
                                 ["-p", "gf2-core", "--example", example.name])
        build_record(self.arms, driver)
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
                self.assertEqual(cmd[0].name, "bench-pin.sh")
                self.assertEqual(cmd[1], "perf")
                return output
            padded = "-" * d37.LAYOUT_PAD in str(argv[0])
            tip = d37.SIDE_DIRS["tip"] in argv[0].parts
            ir = 1600 if padded and tip and argv[1] == "ordered" else 1500
            stats.write_text(perf_count_text(500 + k * ir, 100 + 2 * k))
            return output

        with patch.object(subprocess, "check_output", run):
            self.run_count(driver)
            self.run_timed(driver)
            timed_result = self.results
            self.results = self.root / "dry"
            self.run_timed(driver, dry=True)
        self.assertTrue(json.loads((self.results / "run.jsonl").read_text().splitlines()[0])["dry"])
        self.assertFalse((self.results / "timed.json").exists())
        records = list(map(json.loads, (timed_result / "run.jsonl").read_text().splitlines()))[1:]
        self.assertEqual({row.get("event") for row in records}, {"sample", None})
        for row in records:
            self.assertEqual((row["calling_thread"], row["calling_thread_reason"]), ("main", NO_POOL))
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
            self.assertEqual(set(row["fault_layouts"]), {"short", "padded"})
            result = json.loads((self.results / "timed.json").read_text())[row["unit"]]
            self.assertEqual((result["a6"], result["a7"], result["verdict"]), (2, 2, "block"))

        # --locations re-decides recorded readings without retiming.
        self.results = self.root / "split"

        def split(args, launcher, unit, fx, inputs, alignment, *rest):
            return dict(ratio=1.2 if alignment == 6 else 1.0, undecided=False)

        with (patch.object(timed, "measure", side_effect=split),
              patch.object(subprocess, "check_output", run)):
            self.run_timed(driver)
        timed_json = self.results / "timed.json"
        self.assertEqual(json.loads(timed_json.read_text())[ordered["unit"]]["verdict"],
                         "needs-location")
        locations = self.root / "locations.json"
        locations.write_text(json.dumps({ordered["unit"]: "kernel"}))
        argv = ["timed", self.arms, self.units, self.results, "--counts", self.counts,
                "--driver", driver, "--locations", locations]

        def decide_only(*extra, results=self.results):
            argv[3] = results
            with (patch.object(timed, "measure", side_effect=AssertionError("retimed")),
                  patch.object(sys, "argv", list(map(str, [*argv, *extra]))),
                  contextlib.redirect_stderr(io.StringIO()) as error):
                try:
                    timed.main()
                except SystemExit:
                    return error.getvalue()
            return None

        log = self.results / "run.jsonl"
        recorded = log.read_text().splitlines()
        self.assertIsNone(decide_only())
        result = json.loads(timed_json.read_text())[ordered["unit"]]
        self.assertEqual((result["location"], result["verdict"]), ("kernel", "D-59"))
        appended = log.read_text().splitlines()[len(recorded):]
        self.assertEqual([json.loads(row)["event"] for row in appended], ["decision"])
        self.assertIn("requires completed timings",
                      decide_only("--resolve-splits", results=self.root / "none"))
        log.write_text("\n".join(recorded[:-1]) + "\n")
        self.assertIn("lack a completed reading", decide_only("--resolve-splits"))

    @contextlib.contextmanager
    def gfpn_fault_witness(self, fault_rate, invoked, *, faults_only=False, sample_calls=None):
        real_run = subprocess.run
        repeats = {}

        def fixture(cmd, **kwargs):
            if cmd[0] != "taskset":
                return real_run(cmd, **kwargs)
            (Path(cmd[-1]) / "fixture.json").write_text(json.dumps(dict(cell=cmd[-3], master_seed=7)))

        def witness(cmd, **kwargs):
            argv = cmd[cmd.index("--") + 1:]
            calls = int(argv[argv.index("--min-sample-ms") + 1])
            workers = int(argv[argv.index("--workers") + 1])
            side = next(side for side in d37.SIDES if d37.SIDE_DIRS[side] in argv[0].parts)
            padded = "-" * d37.LAYOUT_PAD in str(argv[0])
            key = workers, padded, side, calls
            rep = repeats.get(key, 0)
            repeats[key] = rep + 1
            invoked.append(key)
            if sample_calls:
                calls = sample_calls(workers, padded, side, rep, calls)
            faults = fault_rate(workers, padded, side, rep)
            events = count.FAULT if faults_only else f"{count.IR},{count.FAULT}"
            self.assertEqual(cmd[cmd.index("-e") + 1], events)
            stats = perf_count_text(1000 * calls, faults * calls)
            if faults_only:
                stats = "\n".join(line for line in stats.splitlines() if count.FAULT in line)
            cmd[cmd.index("-o") + 1].write_text(stats)
            return json.dumps(dict(cell="field/op/n1", workers=workers, calls=calls))

        with (patch.dict(os.environ, GF2_CCX1_CPUS="6-11"),
              patch.object(subprocess, "run", fixture),
              patch.object(subprocess, "check_output", witness)):
            yield

    def assert_window(self, record, window):
        for rep in record["repetitions"]:
            for side, slope in rep.items():
                if side != "repetition":
                    self.assertEqual([slope[end]["size"] for end in ("short", "long")], window)
                    self.assertGreater(slope["long"]["calls"], slope["short"]["calls"])

    def test_common_window_restarts_all_arms_layouts_and_repetitions(self):
        self.witnesses()
        first, second, *_ = d37.GfpnCompare.windows
        # The second unpadded baseline launch is the one-core null.
        for target in [(1, False, "base", 0), (1, False, "tip", 0), (1, False, "base", 1),
                       (1, True, "base", 1), (6, True, "tip", 1)]:
            with self.subTest(target=target):
                self.counts = self.root / str(target)

                def calls(workers, padded, side, rep, size):
                    if (workers, padded, side, rep) == target and size == first[1]:
                        return first[0]
                    return size

                def rate(workers, padded, side, rep):
                    return 12 if workers == target[0] and side == "tip" else 10

                with (self.gfpn_fault_witness(rate, [], sample_calls=calls),
                      contextlib.redirect_stderr(io.StringIO()) as rejected):
                    self.run_count()
                _, one, many = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
                affected, other = (one, many) if target[0] == 1 else (many, one)
                self.assert_window(affected, second)
                self.assert_window(other, first)
                self.assertEqual(affected["faults"]["verdict"], "rise")
                self.assertEqual(many["instructions"], one["instructions"])
                refusal = json.loads(rejected.getvalue())
                self.assertEqual(refusal["unit"], affected["unit"])
                self.assertEqual(refusal["window"], first)
                last = refusal["repetitions"][-1]
                self.assertTrue(any(pair["long"]["calls"] == pair["short"]["calls"]
                                    for pair in last.values()))

    def test_common_window_distinguishes_equal_length_endpoints(self):
        self.witnesses()
        self.units.write_text("field/op/n1 one-core\n")
        first, second, third, fourth = d37.GfpnCompare.windows
        self.assertEqual(len(str(third[1])), len(str(fourth[1])))

        def calls(workers, padded, side, rep, size):
            return 1 if size in (first[1], second[1]) or (size == third[1] and padded) else size

        with (self.gfpn_fault_witness(lambda *args: 10, [], sample_calls=calls),
              contextlib.redirect_stderr(io.StringIO())):
            self.run_count()
        _, one = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
        self.assert_window(one, fourth)

    def test_common_window_exhaustion_and_resume(self):
        self.witnesses()
        windows = d37.GfpnCompare.windows
        log = self.counts / "run.jsonl"

        def calls(workers, padded, side, rep, size):
            return 1 if workers == 6 and padded and side == "base" else size

        with (self.gfpn_fault_witness(lambda *args: 10, [], sample_calls=calls),
              contextlib.redirect_stderr(io.StringIO()) as rejected,
              self.assertRaisesRegex(ValueError, "no common")):
            self.run_count()
        self.assertEqual([json.loads(line)["window"] for line in rejected.getvalue().splitlines()],
                         windows)
        prefix = log.read_bytes()
        header, one = map(json.loads, prefix.splitlines())
        self.assertEqual(header["windows_ms"], windows)
        with self.assertRaisesRegex(ValueError, "configuration"):
            self.run_count(d37.DEFAULT_DRIVER, "--reps", "3")
        with (patch.dict(d37.GfpnCompare.count_config, windows_ms=windows[::-1]),
              self.assertRaisesRegex(ValueError, "configuration")):
            self.run_count()

        def resume_calls(workers, padded, side, rep, size):
            return 1 if size == windows[0][1] else size

        invoked = []
        with (self.gfpn_fault_witness(lambda *args: 10, invoked, sample_calls=resume_calls),
              contextlib.redirect_stderr(io.StringIO())):
            self.run_count()
        self.assertEqual({workers for workers, *_ in invoked}, {6})
        self.assertTrue(log.read_bytes().startswith(prefix))
        many, = map(json.loads, log.read_bytes()[len(prefix):].splitlines())
        self.assertEqual(many["source"], one["unit"])
        self.assertEqual(many["fixture"], one["fixture"])
        self.assert_window(many, windows[1])

    def test_common_window_keeps_metadata_errors_fatal(self):
        self.witnesses()
        original = d37.exec_record

        def mismatch(argv, env):
            record = original(argv, env)
            if d37.SIDE_DIRS["tip"] in argv[0].parts:
                record["cwd"] = "/other"
            return record

        with (self.gfpn_fault_witness(lambda *args: 10, [], sample_calls=lambda *args: 1),
              patch.object(d37, "exec_record", mismatch),
              self.assertRaisesRegex(ValueError, "unequal witness exec")):
            self.run_count()
        self.assertEqual(len((self.counts / "run.jsonl").read_text().splitlines()), 1)

    def test_common_window_rejects_environment_change_between_repetitions(self):
        self.witnesses()
        self.units.write_text("field/op/n1 one-core\n")
        slope = count.slope
        readings = []

        def changing(*args, **kwargs):
            # The first repetition takes five readings: both arms, the null and both padded arms.
            os.environ["D37_TEST_CHANGE"] = "first" if len(readings) < 5 else "other"
            readings.append(args)
            return slope(*args, **kwargs)

        with (self.gfpn_fault_witness(lambda *args: 10, []),
              patch.object(count, "slope", changing),
              self.assertRaisesRegex(ValueError, "unequal witness exec")):
            self.run_count()

    def test_common_window_fill_pins_retained_repetitions(self):
        self.witnesses()
        self.units.write_text("field/op/n1 one-core\n")
        first, second, third, fourth = d37.GfpnCompare.windows

        def calls(workers, padded, side, rep, size):
            return 1 if size in (first[1], second[1]) else size

        with (self.gfpn_fault_witness(lambda *args: 10, [], sample_calls=calls),
              contextlib.redirect_stderr(io.StringIO())):
            self.run_count()
        log = self.counts / "run.jsonl"
        header, one = map(json.loads, log.read_text().splitlines())
        del one["fault_layouts"]["padded"]
        for side in count.PADDED.values():
            del one["repetitions"][1][side]
        log.write_text(json.dumps(header) + "\n" + json.dumps(one) + "\n")
        prefix = log.read_bytes()

        def fill(sample_calls=None):
            invoked = []
            with (self.gfpn_fault_witness(lambda *args: 10, invoked, faults_only=True,
                                          sample_calls=sample_calls),
                  contextlib.redirect_stderr(io.StringIO())):
                self.run_count(d37.DEFAULT_DRIVER, "--fill-missing-faults")
            return invoked

        with self.assertRaisesRegex(ValueError, "no common"):
            fill(lambda *args: args[-1] if args[-1] == fourth[1] else 1)
        self.assertEqual(log.read_bytes(), prefix)
        retained = one["repetitions"][0]["layout"]["long"]
        retained["size"] = fourth[1]
        log.write_text(json.dumps(header) + "\n" + json.dumps(one) + "\n")
        with self.assertRaisesRegex(ValueError, "window"):
            fill()
        log.write_bytes(prefix)
        with patch.dict(os.environ, D37_TEST_CHANGE="1"), self.assertRaisesRegex(ValueError, "unequal"):
            fill()
        self.assertEqual(fill(), [(1, True, side, size) for side in ("tip", "base") for size in third])
        self.assertTrue(log.read_bytes().startswith(prefix))
        supplement, = map(json.loads, log.read_bytes()[len(prefix):].splitlines())
        self.assert_window(supplement, third)

    def test_padded_faults_select_each_budget_independently(self):
        self.witnesses()
        for affected in (1, 6):
            for verdict in ("within", "rise"):
                with self.subTest(workers=affected, verdict=verdict):
                    self.counts = self.root / f"{affected}-{verdict}"

                    def rate(workers, padded, side, rep):
                        if workers != affected:
                            return 10
                        if not padded:
                            return 10 if side == "base" else 8
                        if verdict == "rise":
                            return 10 if side == "base" else 12
                        return (205, 0)[rep] if side == "base" else (1, 0)[rep]

                    with self.gfpn_fault_witness(rate, []):
                        self.run_count()
                    _, one, many = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
                    flagged, stable = (one, many) if affected == 1 else (many, one)
                    self.assertEqual(many["instructions"], one["instructions"])
                    self.assertEqual(stable["faults"]["verdict"], "within")
                    self.assertFalse(stable["faults"]["unstable"])
                    layouts = flagged["fault_layouts"]
                    self.assertEqual(layouts["short"]["verdict"], "fall")
                    self.assertEqual(layouts["padded"]["verdict"], verdict)
                    self.assertEqual(flagged["faults"]["verdict"], verdict)
                    self.assertEqual(flagged["faults"]["unstable"], verdict == "within")
                    selected = timed.select_units([], {r["unit"]: r for r in (one, many)},
                                                  d37.DEFAULT_DRIVER)
                    self.assertEqual([u.key for u in selected], [flagged["unit"]])

    def test_resumed_noisy_null_keeps_exact_counts_and_nominates_both_budgets(self):
        self.witnesses()
        with self.gfpn_fault_witness(lambda *args: 10, []):
            self.run_count()
        _, one, many = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
        for field in ("null_spread", "padded_null_spread"):
            with self.subTest(field=field):
                old = dict(one, source="callgrind", null_spread=0, padded_null_spread=0)
                old[field] = 100
                counts = {row["unit"]: row for row in (old, many)}
                selected = timed.select_units([], counts, d37.DEFAULT_DRIVER)
                self.assertEqual([u.key for u in selected], list(counts))
                self.assertEqual(old["instructions"]["verdict"], "within")
                self.assertEqual(many["instructions"], old["instructions"])

    def test_resume_reuses_complete_count_without_measurement(self):
        self.witnesses()
        with self.gfpn_fault_witness(lambda *args: 10, []):
            self.run_count()
        log = self.counts / "run.jsonl"
        original = log.read_bytes()
        with (patch.object(count, "slope", side_effect=AssertionError("repeated count")),
              patch.object(count, "callgrind", side_effect=AssertionError("repeated Callgrind"))):
            self.run_count()
            self.run_count(d37.DEFAULT_DRIVER, "--fill-missing-faults")
        self.assertEqual(log.read_bytes(), original)

    def test_historical_raw_recovery_and_fill_only_resume(self):
        self.witnesses()

        def rate(workers, padded, side, rep):
            return (205, 0)[rep] if workers == 1 and padded and side == "base" else 10

        with self.gfpn_fault_witness(rate, []):
            self.run_count()
        log = self.counts / "run.jsonl"
        header, one, many = map(json.loads, log.read_text().splitlines())
        fall = count.instructions([1000, 1000], [900, 900])
        one["instructions"] = many["instructions"] = count.layout_count(fall, fall)
        one["faults"] = count.faults([10, 10], [10, 10])
        one.pop("fault_layouts", None)
        many.pop("fault_layouts", None)
        for rep in many["repetitions"]:
            for side in ("layout", "layout_tip"):
                rep.pop(side, None)
        log.write_text("".join(json.dumps(row, default=float) + "\n" for row in (header, one, many)))
        original = log.read_bytes()

        def split(args, launcher, unit, fx, inputs, alignment, *rest):
            return dict(ratio=1 if alignment == 6 else 1.02, undecided=False)

        with (patch.object(timed, "select_units", side_effect=lambda sample, *_: sample),
              patch.object(timed, "measure", side_effect=split) as measure):
            self.run_timed(dry=True)
        self.assertEqual(measure.call_count, 2)
        result_path = self.results / "timed-dry.json"
        incomplete = json.loads(result_path.read_text())[many["unit"]]
        self.assertEqual(incomplete["fault_evidence"], "incomplete")
        self.assertEqual(incomplete["missing_fault_layouts"], ["padded"])
        self.assertEqual(incomplete["verdict"], "block")
        self.assertEqual(log.read_bytes(), original)

        invoked = []
        with (self.gfpn_fault_witness(lambda *args: 10, invoked, faults_only=True),
              patch.object(count, "callgrind", side_effect=AssertionError("repeated Callgrind")),
              patch.object(count, "count", side_effect=AssertionError("repeated full count")),
              contextlib.redirect_stderr(io.StringIO()) as stderr):
            self.run_count(d37.DEFAULT_DRIVER, "--fill-missing-faults")
            self.run_count(d37.DEFAULT_DRIVER, "--fill-missing-faults")
        notice, = stderr.getvalue().splitlines()
        self.assertIn(many["unit"], notice)
        self.assertIn('"missing_fault_layouts": ["padded"]', notice)
        self.assertEqual(len(invoked), 8)
        self.assertEqual({(workers, padded) for workers, padded, _, _ in invoked}, {(6, True)})
        self.assertEqual([(side, calls) for _, _, side, calls in invoked],
                         [(side, calls) for side in ("base", "tip", "tip", "base")
                          for calls in (200, 1000)])
        self.assertEqual(log.read_bytes()[:len(original)], original)
        supplement, = map(json.loads, log.read_bytes()[len(original):].splitlines())
        self.assertEqual(supplement["unit"], many["unit"])
        for rep in supplement["repetitions"]:
            left = rep["layout"]["short"]["exec"]
            self.assertEqual(left, rep["layout_tip"]["short"]["exec"])
            short = many["repetitions"][0]["base"]["short"]["exec"]
            self.assertEqual(left["path_bytes"], [n + d37.LAYOUT_PAD for n in short["path_bytes"]])
        with patch.object(timed, "measure", side_effect=split) as measure:
            self.run_timed(dry=True)
        self.assertEqual([call.args[2].key for call in measure.call_args_list], [one["unit"]] * 2)
        results = json.loads(result_path.read_text())
        self.assertTrue(results[one["unit"]]["unstable"])
        for result in results.values():
            self.assertEqual(result["fault_evidence"], "complete")
            self.assertEqual(result["verdict"], "D-63")
        decisions = [row for row in map(json.loads, (self.results / "run.jsonl").read_text().splitlines())
                     if row.get("event") == "decision"]
        self.assertEqual(decisions, [dict(incomplete, event="decision", unit=many["unit"])])
        with patch.object(timed, "measure", side_effect=AssertionError("repeated timing")):
            self.run_timed(dry=True)
            log.write_bytes(original)
            with self.assertRaisesRegex(ValueError, "fill-missing-faults"):
                self.run_timed(dry=True)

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
            self.assertEqual(cmd[0].name, "bench-pin.sh")
            self.assertEqual(kwargs["env"]["GF2_CCX1_CPUS"], "7" if workers == 1 else "6-11")
            sample["ns_per_call"] = 100
            if alignment == "a6" and side == tip:
                sample["ns_per_call"] = 102 if len(invoked) <= 10 else 104
                if len(invoked) in (2, 12):
                    sample["ns_per_call"] = 130
            return json.dumps(sample)

        def profile(args, unit, fx, side, out, pad):
            return dict(calls=[50, 60, 700, 800], exec=dict(argv_bytes=100 + pad, path_bytes=[30 + pad]))

        with (patch.dict(os.environ, GF2_CCX1_CPUS="6-11"),
              patch.object(subprocess, "run", fixture),
              patch.object(subprocess, "check_output", witness),
              patch.object(count, "callgrind", side_effect=profile) as cg):
            self.run_count()
            cg.assert_not_called()
            header, twin, core = map(json.loads, (self.counts / "run.jsonl").read_text().splitlines())
            self.assertEqual(header["windows_ms"][0], [200, 1000])
            self.assertEqual(header["sha256"], d37.fingerprints(self.arms))
            self.assertEqual(core["inputs"]["seed"], 111)
            self.assertEqual(core["source"], twin["unit"])
            self.assertEqual(core["instructions"]["verdict"], "noisy")
            self.assertEqual(core["faults"]["verdict"], "rise")
            self.units.write_text("")
            invoked.clear()
            self.run_timed()
            self.run_timed()
            cg.assert_not_called()
            results = json.loads((self.results / "timed.json").read_text())
            self.assertEqual(set(results), {twin["unit"], core["unit"]})
            self.assertEqual(results[core["unit"]]["verdict"], "needs-callgrind")
            before = len(invoked)
            self.run_timed(resolve=True)
            self.run_timed(resolve=True)
            self.assertEqual(len(invoked), before)
            self.assertEqual([call.args[-1] for call in cg.call_args_list], [0, 0, d37.LAYOUT_PAD, d37.LAYOUT_PAD])
            result = json.loads((self.results / "timed.json").read_text())[core["unit"]]
            self.assertEqual(result["verdict"], "placement")
            self.assertEqual(result["a6"], 1.04)
            self.assertEqual(result["a7"], 1)

    def test_noisy_native_decisions(self):
        for a6, a7, expected in [(1.01, 1, "pass"), (1.02, 1.02, "block"),
                                 (1.02, 1, "needs-callgrind"), (1, 1.02, "needs-callgrind")]:
            self.assertEqual(timed.decide(a6, a7, "noisy", 0, None), expected)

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


def check_inverse(source, cell, status):
    """Accept a wrong triangular inverse only from a base arm of FAULTY_INVERSE_BASE."""
    base = source.parent.name == d37.SIDE_DIRS["base"]
    record = source.parent.parent / "build.json"
    faulty = (base and record.exists()
              and json.loads(record.read_text())["revisions"]["base"] == FAULTY_INVERSE_BASE)
    if status not in ((0, WRONG_INVERSE) if faulty else (0,)):
        raise AssertionError(f"{cell}: triangular inverse check exited {status}")


def compare_digests(one, other):
    """Fail on a cell whose results differ. None stands for a tolerated wrong inverse."""
    if one.keys() != other.keys():
        raise AssertionError(f"arms ran different cells: {sorted(one.keys() ^ other.keys())}")
    differing = [cell for cell in one if None not in (one[cell], other[cell]) and one[cell] != other[cell]]
    if differing:
        raise AssertionError(f"results differ between arms: {differing}")


def dense_release(source):
    """Use a retained arm directory or a focused release build's Cargo JSON output.

    Returns and prints a digest of each guard cell's result: every unit row,
    and every operation and field the witness lists. `check_inverse` judges
    each triangular inverse against the clean triangle; a wrong one it
    tolerates has the digest None. A pair or mixed cell must give the result of
    the cell whose operands share one field handle.
    """
    binaries = ({name: source / name for name in d37.Dense.binaries} if source.is_dir()
                else build.locate(d37.Dense, timed_build.artifacts(
                    source.read_text().splitlines())[0]))
    dense, gemm, _ = (binaries[name] for name in d37.Dense.binaries)
    env = dict(os.environ, RAYON_NUM_THREADS="1")
    test = unittest.TestCase()

    def run(*cmd, status=0):
        result = subprocess.run(cmd, env=env, text=True, capture_output=True)
        test.assertEqual(result.returncode, status, (cmd, result.stderr))
        return result.stdout

    for binary in binaries.values():
        count.dump_symbol(binary)
    listing = [json.loads(line)["inputs"]
               for line in run(gemm, "--d37", "describe", "--list").splitlines()]
    field_ids = [line.split(":")[0] for line in run(gemm, "--list").splitlines()
                 if line]
    test.assertEqual([x["selector"] for x in listing], [f"^{name}$" for name in field_ids])
    test.assertEqual(len(field_ids), len(set(field_ids)))
    for row in (DENSE_M31, DENSE_INVERSE,
                "fieldmatrix_gemm\t--test ^gemm_rect/Gf2m4_0x13/Gf2m4_0x13/64x64x64$\t"
                "Gf2mByte Gf2m4_0x13\t13428542715040001011\t12207273274375569134\tone-core\tsquare",
                *UNIT_ROWS):
        for thread in d37.CALLING_THREADS:
            unit = d37.Dense.parse(row)._replace(calling_thread=thread)
            for calls in ("describe", 0, 3):
                arguments = unit.command(source, None, None, 1, calls)[1:]
                output = run(binaries[unit.harness], *arguments)
                unit.sample(output, 1, calls)
    wrong = set()
    for operation in TRTRI_OPERATIONS:
        for field in TRTRI_FIELDS:
            for order in (KIND_ORDER, 64, 256):
                cell = f"{operation} {field} {order} --seed 1"
                result = subprocess.run([dense, "--dense-smoke", *cell.split()],
                                        env=env, text=True, capture_output=True)
                check_inverse(source, cell, result.returncode)
                operand = list(map(int, result.stdout.split()))
                test.assertEqual(len(operand), order * order)
                for row in range(order):
                    cols = range(row + 1) if operation == "trtri-upper" else range(row, order)
                    test.assertTrue(all(operand[row * order + col] for col in cols), cell)
                if result.returncode:
                    wrong.add(cell)
    kinds = [kind.split() for kind in run(dense, "--d37", "list").splitlines()]
    # Each cell with the witness that offers it.
    cells = {arguments.removeprefix("--dense-cell "): binaries[harness]
             for harness, arguments, *_ in (row.split("\t") for row in UNIT_ROWS)}
    listed = {(op, "7" if field == "prime" else field) for op, field in kinds}
    test.assertLessEqual({(op, "7" if field.isdigit() and field != "2" else field)
                          for op, field, *_ in (cell.split() for cell, binary in cells.items()
                                                if binary == dense)}, listed)
    cells.update(dict.fromkeys((f"{op} {field} {KIND_ORDER} --seed 1" for op, field in sorted(listed)), dense))
    digests = {}
    for cell, binary in cells.items():
        def result(cell):
            return run(binary, "--d37", "result", "--dense-cell", *cell.split())
        output = result(cell)
        test.assertTrue(any(map(int, output.split())), cell)
        test.assertEqual(output, run(binary, "--d37", "result", "--from-pool", "--dense-cell",
                                     *cell.split()), cell)
        shared = cell.replace("-pair", "").replace("-mixed", "")
        if shared != cell:
            test.assertEqual(output, result(shared), cell)
        digests[cell] = None if cell in wrong else hashlib.sha256(output.encode()).hexdigest()[:16]
        print(cell, digests[cell] or "wrong inverse")
    operations = {op for op, _ in kinds}
    for field in {field for _, field in kinds}:
        name = "7" if field == "prime" else field
        for operation in sorted(operations - {op for op, f in kinds if f == field}):
            run(dense, "--d37", "describe", "--dense-cell", operation, name, "4", "--seed", "1", status=2)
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
    for order, seed, status in (("4", "2", 3), ("5", "1", 2)):  # A singular basis; unequal blocks.
        for mode in ("1", "result"):
            run(dense, "--d37", mode, "--dense-cell", "minpoly-low", "7", order, "--seed", seed, status=status)
    run(dense, "--d37", "describe", "--dense-cell", "inv", *args[2:], status=2)
    for operation, field in (("sparse-matvec", "quotient-7"), ("sparse-rref", "runtime-7"), ("pluq", "0x13"), ("pluq", "x-7"), ("dot", "0x11d-pair"),
                             ("dot", "runtime-0x1002d-pair"), ("dot", "runtime-0x11d-mixed"),
                             ("sparse-matvec", "runtime-0x1002d-mixed")):
        run(dense, "--d37", "describe", "--dense-cell", operation, field, "4", "--seed", "1", status=2)
    for operation, field, shape in (("fgemm", "7", "4x5x6"), ("charpoly", "2", "4x5x6"), ("pluq", "2", "4"),
                                    ("sparse-matmat", "quotient-49", "4x5x6"), ("trsm-upper", "byte-0x11d", "4x5x6"), ("operator", "2", "4x5"), ("operator", "2", "4x5x4097")):
        run(dense, "--d37", "describe", "--dense-cell", operation, field, shape, "--seed", "1", status=2)
    for mode, operation, field in (("--dense-cell", "trtri-upper", "7"), ("--dense-smoke", "combine", "7"),
                                   ("--dense-smoke", "dot", "runtime-0x11d")):
        run(dense, mode, operation, field, "4", "--seed", "1", status=2)
    with patch.dict(env, {"GF2_DENSE_COMPARE_GF256": "1"}):
        run(dense, "--d37", "describe", *args, status=2)
        run(gemm, "--d37", "describe", *product.arguments.split(), status=2)
    print(f"Dense release checks passed on {len(field_ids)} field registrations and "
          f"{len(digests)} dense cells, {len(UNIT_ROWS)} of them unit rows.")
    return digests


if __name__ == "__main__":
    if len(sys.argv) in (3, 4) and sys.argv[1] == "--dense-release":
        arms = [dense_release(Path(arm)) for arm in sys.argv[2:]]
        compare_digests(arms[0], arms[-1])
    else:
        unittest.main()
