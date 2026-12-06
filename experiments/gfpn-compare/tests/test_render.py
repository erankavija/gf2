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

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("gfpn_render", ROOT / "experiments/gfpn-compare/render.py")
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules["gfpn_render"] = MODULE
SPEC.loader.exec_module(MODULE)
GRID = ROOT / "experiments/gfpn-compare/tests/fixtures/render/grid.json"
RENDERER = ROOT / "experiments/gfpn-compare/render.py"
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
            unit(GEMM, "one-core", 900.0, 1000.0),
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
    def test_shuffled_records_render_byte_identical_outputs(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            reference = render(root / "ordered", write(root / "ordered-logs", logs()))
            for seed in range(4):
                shuffled = logs()
                for records in shuffled.values():
                    random.Random(seed).shuffle(records)
                self.assertEqual(render(root / f"out-{seed}", write(root / f"logs-{seed}", shuffled)), reference, seed)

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

    def result_data(self, budget: str) -> dict[str, Any]:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paths = write(root / "logs", logs())
            grid = json.loads(GRID.read_text())
            by_workload = {MODULE.canonical(c["workload"]): c["id"] for c in grid["cells"]}
            rows = {}
            for index, path in enumerate(paths):
                _, _, groups = MODULE.load(path, by_workload, [b["budget"] for b in grid["budgets"]])
                for cell in grid["cells"]:
                    status, detail, selected = MODULE.select(groups.get((cell["id"], budget), []))
                    medians = selected["medians_ns"] if selected else {}
                    arm = selected["denominator_arm"] if selected else None
                    rows[(index, cell["id"], budget)] = {
                        "status": status, "detail": detail, "gf2_ns": medians.get("gf2"), "ref_ns": medians.get(arm), "ref_arm": arm,
                        "kind": selected["denominator_kind"] if selected else None,
                        "ratio": selected["ratio"] if status in {"measured", "fallback"} else None}
            return MODULE.result_data(grid["cells"], budget, rows, 1)

    def test_result_cells_are_ordered_by_baseline_speed_ascending(self) -> None:
        data = self.result_data("one-core")
        self.assertEqual([c["id"] for c in data["cells"]], ["7^2/rref/n256-r128", "7^2/rref/m256-n512-full-rank", "7^2/gemm/n256"])
        self.assertEqual(data["omitted"], 2)

    def test_result_counts_and_medians_derive_from_the_plotted_rows(self) -> None:
        stats = self.result_data("one-core")["stats"]
        self.assertEqual((stats["baseline"]["behind"], stats["now"]["behind"]), (2, 0))
        self.assertAlmostEqual(stats["baseline"]["median"], 1e6 / 1.1e6, places=9)
        self.assertAlmostEqual(stats["now"]["median"], 4e6 / 3.6e6, places=9)
        self.assertAlmostEqual(stats["baseline"]["slowest"], 1e6 / 1.2e6, places=9)
        self.assertAlmostEqual(stats["now"]["slowest"], 1e6 / 9.5e5, places=9)

    def test_result_counts_fallback_denominators_per_window(self) -> None:
        data = self.result_data("core-set")
        self.assertEqual([c["id"] for c in data["cells"]], ["7^2/gemm/n64"])
        self.assertEqual(data["fallback"], [1, 0])
        self.assertEqual(data["stats"]["baseline"]["behind"], 1)

    def test_result_figure_states_windows_host_and_provisional_current(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paths = write(root / "logs", logs())
            text = render(root / "out", paths, "--provisional")["result-one-core.svg"].decode()
            for expected in (*DATES, "host not recorded", "its own window", "the closure window has not run", "2 → 0"):
                self.assertIn(expected, text)

    def test_series_orders_and_three_values_per_point(self) -> None:
        grid = json.loads(GRID.read_text())["cells"]
        other = [{**c, "id": c["id"].replace("7^2", "31^2"), "workload": {**c["workload"], "field": "31^2"}} for c in grid]
        timings = {"7^2/gemm/n64": (1000.0, 500.0, 250.0, 500.0), "7^2/gemm/n256": (4000.0, 500.0, 500.0, 500.0),
                   "7^2/gemm/n512": (3000.0, 600.0, 200.0, 800.0)}
        rows = {}
        for index in (0, 1):
            for cell in grid + other:
                gf2_base, ref_base, gf2_now, ref_now = timings.get(cell["id"].replace("31^2", "7^2"), (1.0, 1.0, 1.0, 1.0))
                gf2, ref = (gf2_base, ref_base) if index == 0 else (gf2_now, ref_now)
                rows[(index, cell["id"], "one-core")] = {"status": "measured", "detail": "", "gf2_ns": gf2, "ref_ns": ref, "ref_arm": "r",
                                                         "kind": "native", "ratio": gf2 / ref}
        rows[(1, "31^2/gemm/n512", "one-core")]["ratio"] = None
        data = MODULE.series_data(grid + other, "gemm", "dense-random", "one-core", rows, 1)
        self.assertEqual(list(data["fields"]), ["7^2", "31^2"])
        self.assertEqual(data["orders"], [64, 256, 512])
        self.assertEqual([p["order"] for p in data["fields"]["7^2"]], [64, 256, 512])
        self.assertEqual([p["order"] for p in data["fields"]["31^2"]], [64, 256])
        self.assertEqual(data["omitted"], 1)
        for point, expected in zip(data["fields"]["7^2"], ((0.5, 2.0), (0.125, 1.0), (0.2, 4.0))):
            self.assertAlmostEqual(point["baseline"], expected[0])
            self.assertAlmostEqual(point["now"], expected[1])
            self.assertEqual(point["reference"], 1.0)
        for operation, regime in (("rref", "full-rank"), ("ple", "full-rank")):
            self.assertEqual(MODULE.series_data(grid, operation, regime, "one-core", rows, 1)["orders"], [])

    def test_series_cover_ple_and_charpoly_orders_and_values(self) -> None:
        def cell(field: str, operation: str, order: int, regime: Any) -> dict[str, Any]:
            return {"id": f"{field}/{operation}/n{order}/{regime}", "workload": {"field": field, "operation": operation, "rows": order,
                                                                                  "cols": order, "regime": regime}}
        grid = [cell(f, op, n, regime) for f in ("7^2", "3^5")
                for op, regime, orders in (("ple", "full-rank", (64, 256)), ("ple", {"rank": 128}, (256,)), ("charpoly", "dense-random", (64, 256)))
                for n in orders]
        # (gf2 baseline, reference baseline, gf2 now, reference now) per order
        timings = {64: (800.0, 400.0, 100.0, 300.0), 256: (9000.0, 3000.0, 1500.0, 2500.0)}
        rows = {}
        for index in (0, 1):
            for c in grid:
                gf2_base, ref_base, gf2_now, ref_now = timings[c["workload"]["rows"]]
                gf2, ref = (gf2_base, ref_base) if index == 0 else (gf2_now, ref_now)
                rows[(index, c["id"], "one-core")] = {"status": "measured", "detail": "", "gf2_ns": gf2, "ref_ns": ref, "ref_arm": "r",
                                                      "kind": "native", "ratio": gf2 / ref}
        expected = {64: (0.5, 3.0), 256: (1 / 3, 2500.0 / 1500.0)}
        for operation, regime, cells in (("ple", "full-rank", 4), ("charpoly", "dense-random", 4)):
            data = MODULE.series_data(grid, operation, regime, "one-core", rows, 1)
            self.assertEqual(data["orders"], [64, 256], operation)
            self.assertEqual(list(data["fields"]), ["7^2", "3^5"], operation)
            self.assertEqual(sum(len(p) for p in data["fields"].values()), cells, operation)
            self.assertEqual(data["omitted"], 0, operation)
            for points in data["fields"].values():
                self.assertEqual([p["order"] for p in points], [64, 256], operation)
                for point in points:
                    baseline, now = expected[point["order"]]
                    self.assertAlmostEqual(point["baseline"], baseline, msg=operation)
                    self.assertAlmostEqual(point["now"], now, msg=operation)
                    self.assertEqual(point["reference"], 1.0, operation)

    def test_series_figures_state_the_scope_and_the_rref_exclusion(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            text = render(root / "out", write(root / "logs", logs()))["series-gemm-one-core.svg"].decode()
            for expected in (*DATES, "its own window", "Row echelon form is left out", "7^2", "gf2 now", "Fastest reference"):
                self.assertIn(expected, text)


if __name__ == "__main__":
    unittest.main()
