from __future__ import annotations

import importlib.util
import json
import random
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
RENDERER = ROOT / "experiments/gfpn-compare/render.py"
sys.path.insert(0, str(RENDERER.parent))
SPEC = importlib.util.spec_from_file_location("gfpn_render", RENDERER)
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules["gfpn_render"] = MODULE
SPEC.loader.exec_module(MODULE)
GRID = ROOT / "experiments/gfpn-compare/tests/fixtures/render/grid.json"
OUTPUTS = ("result-one-core.svg", "result-core-set.svg", "series-gemm-one-core.svg", "series-ple-one-core.svg",
           "series-charpoly-core-set.svg", "cells.md")
DATES = ("2026-11-27", "2026-12-01")
TORN = b'{"event":"unit","unit":{"complete":tr'
GEMM = {"field": "7^2", "operation": "gemm", "rows": 64, "cols": 64, "regime": "dense-random"}
GEMM_256, GEMM_512 = {**GEMM, "rows": 256, "cols": 256}, {**GEMM, "rows": 512, "cols": 512}
RREF_256 = {"field": "7^2", "operation": "rref", "rows": 256, "cols": 256, "regime": {"rank": 128}}
RREF_512 = {**RREF_256, "cols": 512, "regime": "full-rank"}


def identity(digit: str) -> dict[str, Any]:
    return {key: digit * 64 for key in ("driver_sha256", "gf2_sha256", "fixture_sha256", "configuration_sha256")}


def run(label: str) -> dict[str, Any]:
    return {"event": "run", "snapshot": label, "mode": "window", "budgets": ["one-core", "core-set"],
            "deadline_s": 10, "run": {}, "identity": identity("a"), "configuration": {}}


def unit(cell, budget, gf2, ref=None, kind="native", failure=None, digit="a") -> dict[str, Any]:
    medians = {"gf2": gf2, **({"reference-fast": ref} if ref else {})}
    return {"event": "unit", "unit": {
        "cell": cell, "budget": budget, "identity": identity(digit), "checks": [], "samples": [],
        "medians_ns": {} if failure else medians, "denominator_arm": "reference-fast" if ref and not failure else None,
        "denominator_kind": kind if ref and not failure else "none", "ratio": gf2 / ref if ref and not failure else None,
        "failure": failure, "complete": failure is None}}


def with_rounds(record, rounds):
    record["unit"]["samples"] = [
        {"round": number, "arm": arm, "calls": 2, "ns_per_call": ns}
        for number, readings in enumerate(rounds)
        for arm, ns in zip(record["unit"]["medians_ns"], readings)
    ]
    return record


def logs() -> dict[str, list[Any]]:
    return {
        "baseline": [
            run("baseline"),
            {"event": "check", "cell": GEMM, "budget": "one-core", "check": {"arm": "gf2", "outcome": {"status": "eligible"}}},
            unit(GEMM, "one-core", 1000.0, 1000.0),
            unit(GEMM, "one-core", 1300.0, 1000.0, digit="b"),
            unit(GEMM, "core-set", 2000.0, 1000.0, kind="fallback"),
            unit(GEMM_256, "one-core", 20000.0, 25000.0),
            unit(GEMM_256, "one-core", 0.0, failure="deadline exceeded"),
            unit(GEMM_256, "core-set", 0.0, failure="gf2 failed its check"),
            unit(GEMM_512, "one-core", 2e6, 1e5),
            unit(GEMM_512, "core-set", 1e4, 1e5, kind="fallback"),
            unit(RREF_256, "one-core", 1.2e6, 1e6),
            unit(RREF_512, "one-core", 4.4e6, 4e6),
            {"event": "reuse", "cell": GEMM, "budget": "core-set", "identity": identity("a")},
        ],
        "closure": [
            run("closure"),
            TORN,
            with_rounds(unit(GEMM, "one-core", 900.0, 1000.0), [(600, 1200), (900, 1000), (1500, 800)]),
            unit(GEMM, "core-set", 900.0, 1000.0),
            unit(GEMM_256, "one-core", 17000.0, 25000.0),
            unit(GEMM_256, "core-set", 22000.0),
            unit(GEMM_512, "one-core", 9e4, 1e5),
            unit(GEMM_512, "one-core", 0.0, failure="deadline exceeded", digit="c"),
            unit(RREF_256, "one-core", 9.5e5, 1e6),
            unit(RREF_512, "one-core", 3.6e6, 4e6),
        ],
    }


def write(directory: Path, records_by_log: dict[str, list[Any]]) -> list[Path]:
    paths = []
    for name, records in records_by_log.items():
        path = directory / f"{name}.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"".join(b"\n" + (r if isinstance(r, bytes) else json.dumps(r).encode() + b"\n") for r in records))
        paths.append(path)
    return paths


def render(output: Path, paths: list[Path], *flags: str) -> dict[str, bytes]:
    subprocess.run([sys.executable, "-B", str(RENDERER), "--grid", str(GRID), "--out", str(output),
                    "--baseline-date", DATES[0], "--now-date", DATES[1], *flags, *map(str, paths)],
                   cwd=ROOT, check=True, capture_output=True)
    return {name: (output / name).read_bytes() for name in OUTPUTS}


class RenderTests(unittest.TestCase):
    def capture_result_figure(self, cell, row, budget="core-set"):
        figures = []
        with patch.object(MODULE, "save", side_effect=lambda figure, path: figures.append(figure)):
            MODULE.result_figure([cell], [budget], {(0, cell["id"], budget): row}, ["closure · host"],
                                 "Closure fields", Path("unused.svg"))
        return figures[0]

    def test_single_eligible_reference_by_scope_and_worker_variant(self):
        winner = "fast/workers-1/variant-0"
        other = "other/workers-6/variant-1"
        record = unit({**GEMM, "operation": "sparse-matvec"}, "core-set", 90, 100)["unit"]
        record["identity"]["references"] = {"fast": {}, "other": {}, "pruned": {}}
        record["denominator_arm"] = winner
        record["medians_ns"] = {"gf2": 90, "gf2-tower": 91, "gf2-runtime": 92,
                                "gf2-pool-worker": 93, winner: 100, other: 110}
        record["samples"] = [{"arm": arm, "cold_scope": "compressed-rows"}
                             for arm in record["medians_ns"] if arm != other]

        def detail(timing, minimum=None):
            return MODULE.cell_row("measured", "", record, record, "gf2",
                                   timing, minimum, True)["detail"]

        label = "single eligible reference"
        self.assertNotIn(label, detail(MODULE.STEADY_STATE))
        self.assertIn(label, detail(MODULE.FIRST_USE))
        del record["medians_ns"][other]
        self.assertIn(label, detail(MODULE.STEADY_STATE))
        self.assertNotIn(label, detail(MODULE.STEADY_STATE, {
            MODULE.STEADY_STATE: MODULE.Minimum(other, 95, "native", False, None)}))
        record["medians_ns"]["fast/workers-6/variant-1"] = 101
        self.assertIn("single eligible reference (2 worker variants)", detail(MODULE.STEADY_STATE))

    def test_weaker_output_contract_follows_the_selected_reference(self):
        workload = {**GEMM, "operation": "sparse-matmul"}
        arm = "linbox-sparse-gfq32-system/workers-1/variant-0"
        reading = unit(workload, "one-core", 90, 100)["unit"]
        minimum = {MODULE.INCLUDING_FIRST_CALL: MODULE.Minimum(arm, 95, "native", False, None)}

        def detail(replacement):
            return MODULE.cell_row("measured", "", reading, reading, "gf2",
                                   MODULE.INCLUDING_FIRST_CALL, replacement, False)["detail"]

        label = "weaker output contract"
        self.assertIn(label, detail(minimum))
        self.assertNotIn(label, detail(None))
        reading["cell"]["operation"] = "sparse-matmat"
        self.assertNotIn(label, detail(minimum))

    def test_round_bounds_pair_times_and_exclude_incomplete_rounds(self):
        result = with_rounds(unit(GEMM, "one-core", 90, 100),
                             [(60, 100), (90, 80), (150, 120), (90000,)])
        grid = [{"id": "7^2/gemm/n64", "workload": GEMM}]
        reading = result["unit"]
        row = MODULE.cell_row("measured", "", reading, reading, "gf2", "including-first-call", None, False)
        rows = {(0, grid[0]["id"], "one-core"): row}
        point, = MODULE.series_data(grid, "gemm", "dense-random", "one-core", rows, 1)["7^2"]
        self.assertEqual(point["gf2_bounds"], [(1e9 / 150, 1e9 / 60)])
        self.assertEqual(point["reference_bounds"], [(1e9 / 120, 1e9 / 80)])
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            outputs = render(root / "out", write(root, {"window": [run("window"), result]}))
            table = outputs["cells.md"].decode()
            self.assertIn("| Ratio min | Ratio max |", table)
            self.assertIn("| 0.6000 | 1.2500 |", table)
            for name in ("result-one-core.svg", "series-gemm-one-core.svg"):
                self.assertIn(b"LineCollection_", outputs[name])

    def test_sparse_first_use_and_pool_worker_round_bounds(self):
        workload = {**GEMM, "operation": "sparse-matvec"}
        result = unit(workload, "core-set", 2, 4)
        reading = result["unit"]
        reading["medians_ns"]["gf2-pool-worker"] = 3
        first_use = {"medians_ns": {"gf2": 10, "reference-fast": 20, "gf2-pool-worker": 20},
                     "denominator_arm": "reference-fast", "denominator_kind": "native", "ratio": 0.5}
        with_rounds(result, [(1, 4, 3), (2, 4, 3), (4, 4, 3)])
        cold = {"gf2": (20, 10, 8), "reference-fast": (20, 20, 20), "gf2-pool-worker": (30, 20, 10)}
        for sample in reading["samples"]:
            sample["cold_ns"] = cold[sample["arm"]][sample["round"]]
            sample["cold_scope"] = "compressed-rows"
        steady = MODULE.cell_row("measured", "", reading, reading, "gf2", "steady-state", None, True)
        first = MODULE.cell_row("measured", "", reading, first_use, "gf2", "first-use", None, True)
        self.assertEqual(steady["ratio_bounds"], (0.25, 1.0))
        self.assertEqual(steady["pool_ratio_bounds"], (0.75, 0.75))
        self.assertEqual(first["ratio_bounds"], (0.4, 1.0))
        self.assertEqual(first["pool_ratio_bounds"], (0.5, 1.5))
        table = MODULE.table([{"id": "sparse"}], ["core-set"], {(0, "sparse", "core-set"): first}, ["window"])
        self.assertIn("pool-worker ratio range 0.5000–1.5000", table)

    def test_measurement_without_samples_has_no_whiskers(self):
        records = [unit(workload, "one-core", 90, 100) for workload in (GEMM, GEMM_256)]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            outputs = render(root / "out", write(root, {"window": [run("window"), *records]}))
            table = outputs["cells.md"].decode().splitlines()
            header = table[0].strip("| ").split(" | ")
            measured = [line.strip("| ").split(" | ") for line in table if "| measured |" in line]
            self.assertEqual(len(measured), 2)
            for row in measured:
                self.assertEqual(row[header.index("Ratio")], "0.9000")
                self.assertEqual(row[header.index("Ratio min"):header.index("Ratio max") + 1], ["—", "—"])
            for name in ("result-one-core.svg", "series-gemm-one-core.svg"):
                self.assertNotIn(b"LineCollection_", outputs[name])

    def test_sparse_rendering_keeps_legacy_and_both_new_timings_separate(self):
        workload = {**GEMM, "operation": "sparse-matvec"}
        cell = "7^2/sparse-matvec/n64"
        legacy = unit(workload, "one-core", 2, 20)
        current = unit(workload, "one-core", 2, 4, digit="b")
        current["unit"]["first_use"] = {
            "medians_ns": {"gf2": 20, "reference-other": 10},
            "denominator_arm": "reference-other", "denominator_kind": "native", "ratio": 2,
        }
        current["unit"]["samples"] = [
            {"arm": arm, "calls": 2, "cold_ns": ns, "cold_scope": "compressed-rows"}
            for arm, ns in current["unit"]["first_use"]["medians_ns"].items()
        ]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            grid = json.loads(GRID.read_text())
            grid["cells"] = [{"id": cell, "workload": workload}]
            grid_path = root / "grid.json"
            grid_path.write_text(json.dumps(grid))
            paths = write(root, {"earlier": [run("earlier"), legacy], "current": [run("current"), legacy, current]})
            minima = root / "minima.tsv"
            minima.write_text(f"{cell}\tone-core\tfirst-use-from-csr\t0.000010\treference-other\t{paths[1]}\n"
                              f"{cell}\tone-core\tsteady-state\t0.000004\treference-fast\t{paths[1]}\n"
                              f"{cell}\tone-core\t0.000020\treference-fast\t{paths[0]}\n")
            MODULE.render(grid_path, paths, root / "out", DATES, minimum=minima)
            lines = (root / "out/cells.md").read_text().splitlines()
            one_core = [line for line in lines if f"| {cell} | one-core |" in line]
            self.assertEqual(len(one_core), 3)
            self.assertIn("gf2 first call excluded, reference first call included", one_core[0])
            self.assertIn("| 2.000 | 20.000 | — |", one_core[0])
            self.assertIn("| 2.000 | 4.000 | 0.5000 | reference-fast |", one_core[1])
            self.assertIn("| steady-state |", one_core[1])
            self.assertIn("| 20.000 | 10.000 | 2.0000 | reference-other |", one_core[2])
            self.assertIn("| first-use-from-csr |", one_core[2])
            minima.write_text(f"{cell}\tone-core\tfirst-use\t0.000010\treference-other\t{paths[1]}\n")
            with self.assertRaisesRegex(MODULE.RenderError, "no first-use-product-only minimum"):
                MODULE.minimum_readings(minima, {MODULE.canonical(workload): cell}, ["one-core"])

    def test_sparse_legacy_baseline_cannot_use_the_csr_minimum(self):
        workload = {**GEMM, "operation": "sparse-matvec"}
        reading = unit(workload, "one-core", 2, 4)["unit"]
        reading["samples"] = [
            {"arm": "gf2", "calls": 2, "cold_ns": 10},
            {"arm": "reference-fast", "calls": 2, "cold_ns": 20, "cold_scope": "compressed-rows"},
        ]
        reading["first_use"] = {
            "medians_ns": {"gf2": 10, "reference-fast": 20},
            "denominator_arm": "reference-fast", "denominator_kind": "native", "ratio": 0.5,
        }
        replacement = {"first-use-from-csr": MODULE.Minimum("reference-fast", 5, "native", False, None)}
        first = MODULE.cell_row("measured", "", reading, reading["first_use"], "gf2",
                                "first-use", replacement, False)
        self.assertEqual(first["timing"], "first-use-product-only")
        self.assertEqual(first["gf2_ns"], 10)
        self.assertIsNone(first["ratio"])
        self.assertIsNone(first["ref_ns"])
        legacy_minimum = replacement | {
            "first-use-product-only": MODULE.Minimum("older-reference", 8, "native", False, None),
        }
        first = MODULE.cell_row("measured", "", reading, reading["first_use"], "gf2",
                                "first-use", legacy_minimum, False)
        self.assertEqual(first["ratio"], 1.25)
        self.assertEqual(first["ref_arm"], "older-reference")

    def test_earlier_inclusive_record_uses_its_stored_medians_and_names_single_call_arms(self):
        record = unit(GEMM, "one-core", 110, 150)
        record["unit"]["samples"] = [
            {"arm": "gf2", "calls": 2, "ns_per_call": 60},
            {"arm": "gf2", "calls": 1, "ns_per_call": 110},
            {"arm": "reference-fast", "calls": 1, "ns_per_call": 150},
            {"arm": "reference-fast", "calls": 1, "ns_per_call": 150},
        ]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            outputs = render(root / "out", write(root, {"earlier": [run("earlier"), record]}))
            lines = outputs["cells.md"].decode().splitlines()
            rows = [line for line in lines if "| 7^2/gemm/n64 | one-core |" in line]
            self.assertEqual(len(rows), 1)
            self.assertIn("| 110.000 | 150.000 | 0.7333 |", rows[0])
            self.assertIn("| including-first-call | reference-fast |", rows[0])

    def test_shuffled_records_render_byte_identical_outputs(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            reference = render(root / "ordered", write(root / "ordered-logs", logs()))
            for seed in range(4):
                shuffled = logs()
                for records in shuffled.values():
                    rng = random.Random(seed)
                    rng.shuffle(records)
                    for record in records:
                        if isinstance(record, dict) and record["event"] == "unit":
                            rng.shuffle(record["unit"]["samples"])
                self.assertEqual(render(root / f"out-{seed}", write(root / f"logs-{seed}", shuffled)), reference, seed)

    def test_optional_run_members_leave_the_rendering_unchanged(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            reference = render(root / "plain", write(root / "plain-logs", logs()))
            extended = logs()
            for records in extended.values():
                records[0].update(units_sha256="a" * 64, gf2_core_features=[["bench-seed"]])
            self.assertEqual(render(root / "extended", write(root / "extended-logs", extended)), reference)

    def test_every_cell_appears_with_its_status(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            outputs = render(root / "out", write(root / "logs", logs()))
            table = outputs["cells.md"].decode()
            fields = [[f.strip() for f in line.strip("|").split("|")] for line in table.splitlines()[2:]]
            status = {(f[0], f[2], f[3]): f[4] for f in fields}
            self.assertEqual(len(status), 2 * 5 * 2)
            self.assertEqual(status[("1", "7^2/gemm/n64", "one-core")], "identity-conflict")
            self.assertEqual(status[("1", "7^2/gemm/n64", "core-set")], "fallback")
            self.assertEqual(status[("1", "7^2/gemm/n256", "one-core")], "measured")
            self.assertEqual(status[("1", "7^2/gemm/n256", "core-set")], "failed")
            self.assertEqual(status[("2", "7^2/gemm/n256", "core-set")], "no-reference")
            self.assertEqual(status[("2", "7^2/gemm/n512", "one-core")], "identity-conflict")
            self.assertEqual(status[("2", "7^2/rref/n256-r128", "core-set")], "missing")
            self.assertIn("| 20.0000 |", table)

    def test_cells_report_runtime_ratio_without_a_reference_and_carrier_gap(self) -> None:
        records = logs()
        runtime = next(r["unit"] for r in records["closure"] if isinstance(r, dict)
                       and r.get("event") == "unit" and r["unit"]["cell"] == GEMM_256
                       and r["unit"]["budget"] == "core-set")
        runtime["medians_ns"]["gf2-runtime"] = 44000.0
        gap = next(r["unit"] for r in records["closure"] if isinstance(r, dict)
                   and r.get("event") == "unit" and r["unit"]["cell"] == GEMM
                   and r["unit"]["budget"] == "core-set")
        gap["checks"].append({"arm": "gf2-runtime", "outcome": {
            "status": "ineligible", "reason": "gf2 gap: unsupported run-time field"}})
        gap["pruning"] = {
            "tie_margin": 0.01, "margin_source": "floor", "margin_floor": 0.01,
            "fastest_check": {"secs": 0, "nanos": 100}, "tie_limit": {"secs": 0, "nanos": 101},
            "repeated": [], "pruned": [],
        }
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            table = render(root / "out", write(root / "logs", records))["cells.md"].decode()
            header = table.splitlines()[0].split(" | ")
            row = next(line for line in table.splitlines()
                       if line.startswith("| 2 | closure | 7^2/gemm/n256 | core-set | no-reference |"))
            self.assertEqual(row.split(" | ")[header.index("Runtime / const")], "2.0000")
            self.assertIn("gf2-runtime gf2 gap: unsupported run-time field", table)

    def test_both_calling_threads_are_reported_and_older_records_read_unrecorded(self) -> None:
        def with_threads(main: float, pooled: float) -> dict[str, Any]:
            record = unit(GEMM, "core-set", main, 1000.0)
            record["unit"]["medians_ns"]["gf2-pool-worker"] = pooled
            record["unit"]["samples"] = [
                {"arm": arm, "calling_thread": thread} for arm, thread in
                (("gf2", "main"), ("gf2-pool-worker", "pool-worker"), ("reference-fast", "main"))]
            return record

        listed = {**run("closure"), "configuration": {"both_threads": ["7^2/gemm/n64", "7^2/gemm/n256"]}}
        for main, pooled, differ in ((1100.0, 900.0, True), (900.0, 1100.0, True), (900.0, 800.0, False),
                                     (1100.0, 1200.0, False)):
            with self.subTest(main=main, pooled=pooled), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                records = {"baseline": [run("baseline"), unit(GEMM, "core-set", 700.0, 1000.0)],
                           "closure": [listed, with_threads(main, pooled),
                                       unit(GEMM_256, "core-set", 700.0, 1000.0),
                                       unit(GEMM_256, "one-core", 700.0, 1000.0)]}
                outputs = render(root / "out", write(root / "logs", records))
                lines = outputs["cells.md"].decode().splitlines()
                header = lines[0].split(" | ")
                older, newer = (next(line.split(" | ") for line in lines if f"| {name} | 7^2/gemm/n64 | core-set |" in line)
                                for name in ("baseline", "closure"))
                columns = [header.index(name) for name in
                           ("Calling thread", "Pool-worker median (ns)", "Pool-worker ratio")]
                self.assertEqual([older[i] for i in columns], ["unrecorded", "—", "—"])
                self.assertEqual([newer[i] for i in columns], ["main", f"{pooled:.3f}", f"{pooled / 1000:.4f}"])
                self.assertEqual(newer[header.index("Ratio")], f"{main / 1000:.4f}")
                both = header.index("Both readings")
                self.assertEqual((older[both], newer[both]), ("—", "pass" if max(main, pooled) <= 950 else "fail"))
                incomplete = {budget: next(line.split(" | ")[both] for line in lines
                                           if f"| closure | 7^2/gemm/n256 | {budget} |" in line)
                              for budget in ("core-set", "one-core")}
                self.assertEqual(incomplete, {"core-set": "missing", "one-core": "—"})
                self.assertEqual("calling threads disagree" in newer[header.index("Detail")], differ)
                figure = outputs["result-core-set.svg"].decode()
                self.assertIn("gf2 called from a pool worker", figure)
                self.assertNotIn("gf2 called from a pool worker", outputs["result-one-core.svg"].decode())

    def test_three_snapshots_show_ratios_and_unpaired_statuses(self) -> None:
        records = logs()
        records = {"baseline": records["baseline"], "product": [run("product")], "closure": records["closure"]}
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            text = render(root / "out", write(root / "logs", records), "--provisional")["result-core-set.svg"].decode()
            for expected in (*DATES, "host not recorded", "product", "closure window has not run", "0.95", "1.0",
                             "gf2 / reference", "missing", "no-reference", "failed", "fallback"):
                self.assertIn(expected, text)

    def test_reference_minimum_brings_its_own_single_call_classification(self) -> None:
        for shown, fastest, expected in ((2, 1, "gf2, reference-fast"), (1, 2, "gf2")):
            with self.subTest(shown=shown, fastest=fastest), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                window, best = unit(GEMM, "one-core", 95, 200), unit(GEMM, "one-core", 95, 100)
                for record, calls in ((window, shown), (best, fastest)):
                    record["unit"]["samples"] = [{"arm": "gf2", "calls": 1}, {"arm": "reference-fast", "calls": calls}]
                paths = write(root, {"baseline": [run("baseline"), window]})
                source, = write(root, {"reference": [run("reference"), best]})
                minima = root / "minima.tsv"
                minima.write_text(f"7^2/gemm/n64\tone-core\tincluding-first-call\t0.000100\treference-fast\t{source}\n")
                MODULE.render(GRID, paths, root / "out", DATES, minimum=minima)
                row, = [line for line in (root / "out/cells.md").read_text().splitlines()
                        if "| 7^2/gemm/n64 | one-core |" in line]
                self.assertIn("| 95.000 | 100.000 | 0.9500 |", row)
                self.assertIn(f"| including-first-call | {expected} |", row)

    def test_reference_minimum_uses_exact_winner_for_baseline_and_closure(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paths = write(root, {name: [run(name), with_rounds(unit(GEMM, "one-core", 95, 200),
                                                              [(60, 300), (95, 200), (150, 100)])]
                                 for name in ("baseline", "milestone", "closure")})
            best = with_rounds(unit(GEMM, "one-core", 100, 99.6, "fallback"), [(100, 80), (100, 99.6), (100, 120)])
            best["unit"]["identity"]["references"] = {"reference-fast": {}, "pruned": {}}
            source, = write(root, {"reference": [run("reference"), best]})
            minima = root / "minima.tsv"
            minima.write_text(f"7^2/gemm/n64\tone-core\t0.000100\treference-fast\t{source}\n")
            output = root / "out"
            MODULE.render(GRID, paths, output, DATES, minimum=minima)
            rows = [line for line in (output / "cells.md").read_text().splitlines() if "| 7^2/gemm/n64 | one-core |" in line]
            for i in (0, 2):
                self.assertIn("| fallback | 95.000 | 99.600 | 0.9538 |", rows[i])
                self.assertIn("| 0.6024 | 1.5060 |", rows[i])
                self.assertIn("fixed cross-window minimum", rows[i])
                self.assertIn("single eligible reference", rows[i])
            self.assertNotIn("single eligible reference", rows[1])
            self.assertIn("| measured | 95.000 | 200.000 | 0.4750 |", rows[1])
            self.assertIn("| 0.2000 | 1.5000 |", rows[1])
            self.assertIn("fixed cross-window minimum", (output / "result-one-core.svg").read_text())
            readings = MODULE.minimum_readings(minima, {MODULE.canonical(GEMM): "7^2/gemm/n64"}, ["one-core"])
            primary = MODULE.cell_row("measured", "", best["unit"], best["unit"], "gf2", "including-first-call",
                                      readings["7^2/gemm/n64", "one-core"], False)
            self.assertEqual(primary["ref_ns_bounds"], (80, 120))

    def test_thresholds_use_the_time_ratio(self) -> None:
        for ratio, expected in ((0.95, "pass"), (0.951, "above gate"), (1.0, "above gate"), (1.01, "above parity")):
            self.assertEqual(MODULE.ratio_band(ratio), expected)

    def test_series_uses_calls_per_second_for_each_snapshot_and_reference(self) -> None:
        grid = json.loads(GRID.read_text())["cells"]
        rows = {(i, cell["id"], "one-core"): {"gf2_ns": 2000 * (i + 1), "ref_ns": 1000 / (i + 1),
                 "gf2_ns_bounds": None, "ref_ns_bounds": None, "status": "measured", "ratio": 2 * (i + 1) ** 2}
                for i in range(3) for cell in grid}
        rows[1, grid[0]["id"], "one-core"].update(gf2_ns=None, ref_ns=None, status="missing")
        for operation, regime in (("gemm", "dense-random"), ("ple", "full-rank"), ("charpoly", "dense-random")):
            series_grid = [{**c, "workload": {**c["workload"], "operation": operation, "regime": regime}}
                           if c["workload"]["operation"] == "gemm" else c for c in grid]
            points = MODULE.series_data(series_grid, operation, regime, "one-core", rows, 3)["7^2"]
            self.assertEqual([p["order"] for p in points], [64, 256, 512])
            self.assertEqual(points[0]["gf2"], [500000, None, 1e9 / 6000])
            self.assertEqual(points[1]["reference"], [1000000, 2000000, 3000000])

    def test_series_keeps_reference_when_gf2_median_is_missing(self) -> None:
        cell = {"id": "7^2/gemm/n64", "workload": GEMM}
        result = unit(GEMM, "one-core", 90, 1000)
        reading = result["unit"]
        del reading["medians_ns"]["gf2"]
        with_rounds(result, [(800,), (1000,), (1200,)])
        fixed = {"including-first-call": MODULE.Minimum("reference-other", 500, "native", False, (400, 800))}
        for minimum, rate, span in ((None, 1e6, (1e9 / 1200, 1e9 / 800)), (fixed, 2e6, (1e9 / 800, 1e9 / 400))):
            with self.subTest(minimum=minimum is not None):
                row = MODULE.cell_row("measured", "", reading, reading, "gf2", "including-first-call", minimum, False)
                self.assertEqual((row["status"], row["ratio"]), ("missing", None))
                point, = MODULE.series_data([cell], "gemm", "dense-random", "one-core",
                                            {(0, cell["id"], "one-core"): row}, 1)["7^2"]
                self.assertEqual((point["gf2"], point["gf2_bounds"]), ([None], [None]))
                self.assertEqual((point["reference"], point["reference_bounds"]), ([rate], [span]))

    def test_series_keeps_the_cross_window_reference_whatever_the_unit_status(self) -> None:
        best = with_rounds(unit(GEMM, "one-core", 100, 500), [(100, 400), (100, 500), (100, 800)])
        cases = {"missing": [], "failed": [unit(GEMM, "one-core", 0.0, failure="deadline exceeded")],
                 "identity-conflict": [unit(GEMM, "one-core", 90, 1000), unit(GEMM, "one-core", 90, 1000, digit="b")]}
        for status, units in cases.items():
            with self.subTest(status=status), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                paths = write(root, {name: [run(name), *units] for name in ("baseline", "closure")})
                source, = write(root, {"reference": [run("reference"), best]})
                minima = root / "minima.tsv"
                minima.write_text(f"7^2/gemm/n64\tone-core\t0.0005\treference-fast\t{source}\n")
                drawn = {}
                with patch.object(MODULE, "series_figure",
                                  side_effect=lambda fields, operation, budget, *_: drawn.update({(operation, budget): fields})):
                    MODULE.render(GRID, paths, root / "out", DATES, minimum=minima)
                point = next(p for p in drawn["gemm", "one-core"]["7^2"] if p["order"] == 64)
                self.assertEqual((point["gf2"], point["gf2_bounds"]), ([None] * 2, [None] * 2))
                self.assertEqual((point["reference"], point["reference_bounds"]),
                                 ([2e6] * 2, [(1e9 / 800, 1e9 / 400)] * 2))
                row = next(line for line in (root / "out/cells.md").read_text().splitlines()
                           if "| 7^2/gemm/n64 | one-core |" in line)
                self.assertIn(f"| {status} |", row)
                self.assertIn("fixed cross-window minimum", row)

    def test_expected_pool_worker_without_reading_has_missing_status_marker(self) -> None:
        cell = {"id": "7^2/gemm/n64"}
        reading = unit(GEMM, "core-set", 2, 4)["unit"]
        row = MODULE.cell_row("measured", "", reading, reading, "gf2", "including-first-call", None, True)
        self.assertEqual((row["ratio"], row["pool_ratio"], row["both"]), (0.5, None, "missing"))

        figure = self.capture_result_figure(cell, row)
        try:
            axis, = figure.axes
            missing = next(collection for collection in axis.collections if collection.get_label() == "missing")
            self.assertEqual([float(point[0]) for point in missing.get_offsets()], [1.18])
            self.assertIn("missing", [text.get_text() for text in axis.get_legend().get_texts()])
        finally:
            MODULE.plt.close(figure)

    def test_missing_sparse_first_use_is_marked_for_each_expected_calling_thread(self) -> None:
        cell = {"id": "7^2/sparse-matvec/n64"}
        workload = {**GEMM, "operation": "sparse-matvec"}
        reading = unit(workload, "core-set", 2, 4)["unit"]
        reading["first_use"] = {"medians_ns": {"reference-fast": 20},
                                "denominator_arm": "reference-fast", "denominator_kind": "native", "ratio": None}
        row = MODULE.cell_row("measured", "", reading, reading, "gf2", "steady-state", None, True)
        row["first_use"] = MODULE.cell_row("measured", "", reading, reading["first_use"], "gf2",
                                           MODULE.FIRST_USE, None, True)
        self.assertEqual((row["ratio"], row["first_use"]["ratio"], row["first_use"]["both"]),
                         (0.5, None, "missing"))

        figure = self.capture_result_figure(cell, row)
        try:
            axis, = figure.axes
            missing = next(collection for collection in axis.collections if collection.get_label() == "missing")
            positions = sorted(round(float(point[0]), 6) for point in missing.get_offsets())
            self.assertEqual(positions, [0.82, 1.18, 1.36])
            self.assertIn("missing", [text.get_text() for text in axis.get_legend().get_texts()])
        finally:
            MODULE.plt.close(figure)

    def test_sparse_cell_without_a_unit_marks_every_expected_reading(self) -> None:
        cell = {"id": "7^2/sparse-matvec/n64"}
        row = MODULE.cell_row("missing", "", None, None, "gf2", "steady-state", None, True)
        figure = self.capture_result_figure(cell, row)
        try:
            axis, = figure.axes
            missing = next(collection for collection in axis.collections if collection.get_label() == "missing")
            self.assertEqual(sorted(round(float(point[0]), 6) for point in missing.get_offsets()), [0.82, 1.0, 1.18, 1.36])
        finally:
            MODULE.plt.close(figure)

    def test_working_and_held_out_select_carriers_even_if_no_median(self) -> None:
        tower = {**GEMM, "field": "31^6"}
        other = {**GEMM, "field": "7^6"}
        grid = json.loads(GRID.read_text())
        grid["fields"] = [{"field": c["field"], "p": int(c["field"].split("^")[0]), "degree": 6,
                           "modulus": [28, 0, 0, 0, 0, 0, 1]} for c in (tower, other)]
        grid["cells"] = [{"id": c["field"] + "/gemm/n64", "workload": c} for c in (tower, other)]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            grid_path = root / "grid.json"
            grid_path.write_text(json.dumps(grid))
            for held in (False, True):
                label = "held-out" if held else "working"
                header = run(label)
                header["configuration"] = {"offgrid_sha256": "a" * 64}
                if held:
                    header["configuration"]["held_out_tower"] = tower["field"]
                    header["budgets"] = ["one-core"]
                records = [header]
                for workload in (tower, other):
                    result = unit(workload, "one-core", 300, 100)
                    result["unit"]["medians_ns"]["gf2-tower"] = 95
                    if held and workload == tower:
                        del result["unit"]["medians_ns"]["gf2"]
                    records.append(result)
                paths = write(root, {label: records})
                output = root / label
                MODULE.render(grid_path, paths, output, DATES)
                table = (output / "cells.md").read_text()
                self.assertIn("31^6/gemm/n64 (tower)", table)
                self.assertIn("| 0.9500 |", table)
                self.assertIn("7^6/gemm/n64 |", table)
                self.assertNotIn("7^6/gemm/n64 (tower)", table)
                self.assertEqual("31^6/gemm/n64 |" in table, not held)
                self.assertEqual("core-set" in table, not held)
                self.assertTrue((output / f"{label}.svg").exists())
                if held:
                    incomplete = unit(tower, "one-core", 300, 100)
                    paths = write(root, {label: [header, incomplete]})
                    MODULE.render(grid_path, paths, output, DATES)
                    self.assertIn("31^6/gemm/n64 (tower) | one-core | missing",
                                  (output / "cells.md").read_text())
                else:
                    self.assertIn("31^6/gemm/n64 (tower) | core-set | missing", table)


if __name__ == "__main__":
    unittest.main()
