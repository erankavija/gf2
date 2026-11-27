from __future__ import annotations

import hashlib
import json
import random
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parents[3]
FIXTURES = ROOT / "experiments/gfpn-compare/tests/fixtures/render"
RENDERER = ROOT / "experiments/gfpn-compare/render.py"
OUTPUT_NAMES = ("ratio.svg", "throughput.svg", "progress.svg", "cells.md")
CELLS_SHA256 = "d572622958eda6d8b3639a837796fbd754d6fe46e60c2341c466da465a2c0ace"
TORN_APPEND = b'{"event":"unit","unit":'

CELL_64 = {
    "field": "7^2",
    "operation": "gemm",
    "rows": 64,
    "cols": 64,
    "regime": "dense-random",
}
CELL_256 = {**CELL_64, "rows": 256, "cols": 256}
CELL_512 = {**CELL_64, "rows": 512, "cols": 512}
RREF_256 = {"field": "7^2", "operation": "rref", "rows": 256, "cols": 256, "regime": {"rank": 128}}
RREF_512 = {**RREF_256, "cols": 512, "regime": "full-rank"}


def _identity(digit: str) -> dict[str, Any]:
    return {
        "driver_sha256": digit * 64,
        "gf2_sha256": "1" * 64,
        "fixture_sha256": "2" * 64,
        "configuration_sha256": "3" * 64,
        "master_seed": 1,
    }


ID_A, ID_B, ID_C = _identity("a"), _identity("b"), _identity("c")

sys.path.insert(0, str(RENDERER.parent))
import render as renderer


def _run(snapshot: str) -> dict[str, Any]:
    return {
        "event": "run",
        "snapshot": snapshot,
        "mode": "window",
        "budgets": ["one-core", "core-set"],
        "deadline_s": 10,
        "run": {},
        "identity": ID_A,
        "configuration": {},
    }


def _unit(
    cell: dict[str, Any],
    budget: str,
    medians: dict[str, float],
    denominator_kind: str,
    ratio: float | None,
    *,
    failure: str | None = None,
    checks: list[dict[str, Any]] | None = None,
    complete: bool = True,
    identity: dict[str, Any] = ID_A,
) -> dict[str, Any]:
    denominator_arm = "reference-fast" if denominator_kind != "none" and ratio is not None else None
    return {
        "event": "unit",
        "unit": {
            "cell": cell,
            "budget": budget,
            "checks": checks or [],
            "samples": [],
            "medians_ns": medians,
            "denominator_arm": denominator_arm,
            "denominator_kind": denominator_kind,
            "ratio": ratio,
            "failure": failure,
            "complete": complete,
            "identity": identity,
        },
    }


def _reuse(cell: dict[str, Any], budget: str, identity: dict[str, Any]) -> dict[str, Any]:
    return {"event": "reuse", "cell": cell, "budget": budget, "identity": identity}


def _check(cell: dict[str, Any], budget: str, arm: str, outcome: dict[str, Any]) -> dict[str, Any]:
    return {"event": "check", "cell": cell, "budget": budget, "check": {"arm": arm, "outcome": outcome}}


def _sample(cell: dict[str, Any], budget: str, arm: str) -> dict[str, Any]:
    return {
        "event": "sample",
        "cell": cell,
        "budget": budget,
        "sample": {"round": 0, "position": 0, "arm": arm, "calls": 1, "total_ns": 1000, "ns_per_call": 1000.0},
    }


def _synthetic_records() -> dict[str, list[dict[str, Any] | bytes]]:
    return {
        "baseline": [
            _run("baseline"),
            _check(CELL_64, "one-core", "gf2", {"status": "eligible"}),
            _sample(CELL_64, "one-core", "gf2"),
            # Complete units under two identities are an identity conflict.
            _unit(CELL_64, "one-core", {"gf2": 1000.0, "reference-fast": 1000.0}, "native", 1.0),
            _unit(CELL_64, "one-core", {"gf2": 1300.0, "reference-fast": 1000.0}, "native", 1.3, identity=ID_B),
            _reuse(CELL_64, "one-core", ID_A),
            _reuse(CELL_64, "one-core", ID_C),
            _unit(CELL_64, "core-set", {"gf2": 900.0, "reference-fast": 529.4}, "fallback", 1.7),
            _unit(
                CELL_256,
                "one-core",
                {},
                "none",
                None,
                failure="deadline exceeded",
                complete=False,
                identity=ID_B,
            ),
            _unit(CELL_256, "one-core", {"gf2": 20000.0, "reference-fast": 25000.0}, "native", 0.8),
            _unit(
                CELL_256,
                "core-set",
                {},
                "none",
                None,
                failure="reference produced wrong output",
                checks=[
                    {
                        "arm": "reference-fast",
                        "outcome": {"status": "mismatch", "location": "output bytes"},
                    }
                ],
                complete=False,
            ),
            _unit(CELL_512, "one-core", {"gf2": 2_000_000.0, "reference-fast": 100_000.0}, "native", 20.0),
            _unit(CELL_512, "core-set", {"gf2": 10_000.0, "reference-fast": 100_000.0}, "fallback", 0.1),
            _unit(RREF_256, "one-core", {"gf2": 1_200_000.0, "reference-fast": 1_000_000.0}, "native", 1.2),
            _unit(RREF_256, "core-set", {"gf2": 900_000.0, "reference-fast": 1_000_000.0}, "native", 0.9),
            _unit(RREF_512, "one-core", {"gf2": 4_400_000.0, "reference-fast": 4_000_000.0}, "native", 1.1),
            _unit(RREF_512, "core-set", {"gf2": 4_000_000.0, "reference-fast": 4_000_000.0}, "native", 1.0),
        ],
        "product": [
            _run("product"),
            TORN_APPEND,
            _unit(CELL_64, "one-core", {"gf2": 950.0, "reference-fast": 1000.0}, "native", 0.95),
            _unit(CELL_64, "core-set", {"gf2": 800.0, "reference-fast": 650.0}, "fallback", 1.23),
            _unit(CELL_256, "one-core", {"gf2": 18000.0, "reference-fast": 24000.0}, "native", 0.75),
            _reuse(CELL_256, "core-set", ID_A),
            _check(CELL_512, "one-core", "gf2", {"status": "failed", "reason": "deadline exceeded"}),
            _check(CELL_512, "core-set", "gf2", {"status": "mismatch", "location": "row 3"}),
        ],
        "closure": [
            _run("closure"),
            _unit(CELL_64, "one-core", {"gf2": 900.0, "reference-fast": 1000.0}, "native", 0.9),
            _unit(
                CELL_64,
                "core-set",
                {},
                "none",
                None,
                failure="deadline exceeded during timing",
                checks=[
                    {
                        "arm": "gf2",
                        "outcome": {"status": "failed", "reason": "deadline exceeded"},
                    }
                ],
                complete=False,
            ),
            _unit(CELL_256, "one-core", {"gf2": 17000.0, "reference-fast": 25000.0}, "native", 0.68),
            _unit(CELL_256, "core-set", {"gf2": 22000.0}, "none", None),
            _check(CELL_512, "one-core", "gf2", {"status": "eligible"}),
            _sample(CELL_512, "one-core", "gf2"),
            _unit(CELL_512, "core-set", {"gf2": 90_000.0, "reference-fast": 100_000.0}, "native", 0.9),
            _unit(RREF_256, "one-core", {"gf2": 950_000.0, "reference-fast": 1_000_000.0}, "native", 0.95),
            _unit(RREF_512, "one-core", {"gf2": 3_600_000.0, "reference-fast": 4_000_000.0}, "native", 0.9),
        ],
    }


def _write_execution_log(path: Path, records: list[dict[str, Any] | bytes]) -> None:
    """Write ExecutionLog::append framing, including an interrupted append marker."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("wb") as log:
        for record in records:
            if isinstance(record, bytes):
                log.write(b"\n" + record)
            else:
                encoded = json.dumps(record, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                log.write(b"\n" + encoded + b"\n")


def _write_logs(directory: Path, logs: dict[str, list[dict[str, Any] | bytes]]) -> dict[str, Path]:
    paths: dict[str, Path] = {}
    for name, records in logs.items():
        path = directory / f"{name}.execution.jsonl"
        _write_execution_log(path, records)
        paths[name] = path
    return paths


def _table_rows(table: str) -> dict[tuple[str, str, str], list[str]]:
    rows = {}
    for line in table.split("\n\n")[0].splitlines()[2:]:
        fields = [field.strip() for field in line.strip().strip("|").split("|")]
        rows[(fields[0], fields[2], fields[3])] = fields
    return rows


def _grid() -> tuple[list[dict[str, Any]], list[str]]:
    return renderer._grid(FIXTURES / "grid.json")


class RenderGoldenTests(unittest.TestCase):
    def render(self, output: Path, logs: list[Path]) -> dict[str, bytes]:
        subprocess.run(
            [
                sys.executable,
                "-B",
                str(RENDERER),
                "--grid",
                str(FIXTURES / "grid.json"),
                "--out",
                str(output),
                *(str(path) for path in logs),
            ],
            cwd=ROOT,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.assertEqual(sorted(path.name for path in output.iterdir()), sorted(OUTPUT_NAMES))
        return {name: (output / name).read_bytes() for name in OUTPUT_NAMES}

    def snapshot(self, directory: Path, records: list[dict[str, Any] | bytes]) -> renderer.Snapshot:
        path = directory / "log.execution.jsonl"
        _write_execution_log(path, records)
        return renderer._snapshot(path, *_grid())

    def test_synthetic_snapshot_goldens_and_statuses(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_logs(root / "logs", _synthetic_records())
            rendered = self.render(root / "rendered", [logs[name] for name in ("baseline", "product", "closure")])
            for name in OUTPUT_NAMES[:-1]:
                self.assertEqual(rendered[name], (FIXTURES / "golden" / name).read_bytes(), name)
            self.assertEqual(hashlib.sha256(rendered["cells.md"]).hexdigest(), CELLS_SHA256)
            rows = _table_rows(rendered["cells.md"].decode("utf-8"))
            self.assertEqual(len(rows), 30)
            expected = {
                ("1", "7^2/gemm/n64", "one-core"): ("identity-conflict", "—"),
                ("1", "7^2/gemm/n64", "core-set"): ("fallback", "1.7000"),
                ("1", "7^2/gemm/n256", "one-core"): ("measured", "0.8000"),
                ("1", "7^2/gemm/n256", "core-set"): ("failed (wrong-output)", "—"),
                ("1", "7^2/gemm/n512", "one-core"): ("measured", "20.0000"),
                ("1", "7^2/gemm/n512", "core-set"): ("fallback", "0.1000"),
                ("2", "7^2/gemm/n256", "core-set"): ("missing", "—"),
                ("2", "7^2/gemm/n512", "one-core"): ("failed (timeout)", "—"),
                ("2", "7^2/gemm/n512", "core-set"): ("failed (wrong-output)", "—"),
                ("3", "7^2/gemm/n64", "core-set"): ("failed (timeout)", "—"),
                ("3", "7^2/gemm/n256", "core-set"): ("no-reference", "—"),
                ("3", "7^2/gemm/n512", "one-core"): ("interrupted", "—"),
                ("3", "7^2/rref/m256-n512-full-rank", "one-core"): ("measured", "0.9000"),
                ("3", "7^2/rref/n256-r128", "core-set"): ("missing", "—"),
            }
            for key, (status, ratio) in expected.items():
                self.assertEqual((rows[key][4], rows[key][7]), (status, ratio), key)

    def test_driver_framing_skips_midstream_torn_append_and_reads_each_event(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            logs = _write_logs(Path(temporary), _synthetic_records())
            product_bytes = logs["product"].read_bytes()
            self.assertTrue(product_bytes.startswith(b"\n"))
            self.assertIn(b'{"event":"unit","unit":\n{"event":"unit"', product_bytes)

            event_types = set()
            for log in logs.values():
                event_types.update(record["event"] for record in renderer._read_log(log))
            self.assertEqual(event_types, {"run", "check", "sample", "unit", "reuse"})

    def test_malformed_json_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "malformed.jsonl"
            path.write_bytes(b'\n{"event":]\n')
            with self.assertRaises(renderer.RenderError):
                renderer._read_log(path)

    def test_reuse_selects_nothing_without_identity_matched_complete_unit(self) -> None:
        b = _unit(CELL_64, "one-core", {"gf2": 1300.0, "reference-fast": 1000.0}, "native", 1.3, identity=ID_B)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            only_b = self.snapshot(root, [_run("s"), _reuse(CELL_64, "one-core", ID_A), b])
            self.assertEqual(only_b.entries[("7^2/gemm/n64", "one-core")].ratio, 1.3)
            reuse_alone = self.snapshot(root, [_run("s"), _reuse(CELL_256, "one-core", ID_A), b])
            self.assertEqual(reuse_alone.entries[("7^2/gemm/n256", "one-core")].status, "missing")

    def test_complete_units_under_several_identities_conflict(self) -> None:
        a = _unit(CELL_64, "one-core", {"gf2": 1000.0, "reference-fast": 1000.0}, "native", 1.0)
        b = _unit(CELL_64, "one-core", {"gf2": 1000.0}, "none", None, identity=ID_B)
        failed = _unit(CELL_64, "one-core", {}, "none", None, failure="gf2 failed its check", complete=False, identity=ID_C)
        records = [a, b, failed, _reuse(CELL_64, "one-core", ID_A), _reuse(CELL_64, "one-core", ID_B)]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            tables = set()
            for seed in range(6):
                shuffled = list(records)
                random.Random(seed).shuffle(shuffled)
                logs = _write_logs(root / f"logs-{seed}", {"first": [_run("s"), *shuffled], "second": [_run("t"), a]})
                rendered = self.render(root / f"rendered-{seed}", [logs["first"], logs["second"]])
                tables.add(rendered["cells.md"])
            self.assertEqual(len(tables), 1)
            table = tables.pop().decode("utf-8")
            rows = _table_rows(table)
            self.assertEqual(rows[("1", "7^2/gemm/n64", "one-core")][4:8], ["identity-conflict", "—", "—", "—"])
            self.assertEqual(rows[("2", "7^2/gemm/n64", "one-core")][4], "measured")
            conflicts = table.split("\n\n", 1)[1]
            self.assertIn("| 1 | s | 7^2/gemm/n64 | one-core | aaaaaaaaaaaa | 111111111111 | 222222222222 | 333333333333 |", conflicts)
            self.assertIn("| 1 | s | 7^2/gemm/n64 | one-core | bbbbbbbbbbbb |", conflicts)
            self.assertNotIn("cccccccccccc", conflicts)

    def test_rref_is_plotted_against_column_count(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_logs(root / "logs", _synthetic_records())
            throughput = self.render(root / "rendered", [logs["baseline"], logs["closure"]])["throughput.svg"].decode("utf-8")
            panel = throughput.split("7^2 · rref · one-core</text>", 1)[1].split('class="facet"', 1)[0]
            self.assertIn(">256</text>", panel)
            self.assertIn(">512</text>", panel)
            self.assertIn("columns n · GF2 work model throughput", panel)
            self.assertEqual(panel.count('r="3.5"'), 4)

    def test_streamed_failures_without_unit_keep_their_status(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            snapshot = self.snapshot(
                Path(temporary),
                [
                    _run("s"),
                    _check(CELL_64, "one-core", "gf2", {"status": "failed", "reason": "deadline exceeded"}),
                    _check(CELL_64, "core-set", "gf2", {"status": "mismatch", "location": "row 0"}),
                    _check(CELL_256, "one-core", "gf2", {"status": "eligible"}),
                    _check(CELL_256, "one-core", "reference-fast", {"status": "eligible"}),
                    _sample(CELL_256, "one-core", "gf2"),
                    _sample(CELL_256, "core-set", "gf2"),
                ],
            )
            statuses = {key: entry.status for key, entry in snapshot.entries.items()}
            self.assertEqual(statuses[("7^2/gemm/n64", "one-core")], "failed (timeout)")
            self.assertEqual(statuses[("7^2/gemm/n64", "core-set")], "failed (wrong-output)")
            self.assertEqual(statuses[("7^2/gemm/n256", "one-core")], "interrupted")
            self.assertEqual(statuses[("7^2/gemm/n256", "core-set")], "interrupted")
            self.assertEqual(statuses[("7^2/gemm/n512", "one-core")], "missing")

    def test_repeated_snapshot_label_keeps_inputs_and_envelopes_separate(self) -> None:
        def log(reference_ns: float) -> list[dict[str, Any] | bytes]:
            return [
                _run("same"),
                *(
                    _unit(cell, budget, {"gf2": 1000.0, "reference-fast": reference_ns}, "native", 1000.0 / reference_ns)
                    for cell in (CELL_64, CELL_256, CELL_512)
                    for budget in ("one-core", "core-set")
                ),
            ]

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_logs(root / "logs", {"first": log(500.0), "second": log(2000.0)})
            rendered = self.render(root / "rendered", [logs["first"], logs["second"]])
            table = rendered["cells.md"].decode("utf-8")
            self.assertEqual(table.count("| 1 | same |"), 10)
            self.assertEqual(table.count("| 2 | same |"), 10)
            throughput = rendered["throughput.svg"].decode("utf-8")
            envelopes = re.findall(r'<polyline points="([^"]+)" fill="none" stroke="([^"]+)"', throughput)
            self.assertEqual(len(envelopes), 4)
            self.assertEqual(len({points for points, _ in envelopes}), 4)
            self.assertEqual(len({color for _, color in envelopes}), 2)
            self.assertIn("GF2 1 same", throughput)
            self.assertIn("GF2 2 same", throughput)

    def test_out_of_range_ratio_has_overflow_marker_and_true_table_value(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_logs(root / "logs", _synthetic_records())
            rendered = self.render(root / "rendered", [logs["baseline"], logs["closure"]])
            ratio = rendered["ratio.svg"].decode("utf-8")
            # Right-pointing triangle at the 16 end and left-pointing at the 0.25 end.
            self.assertIn('<polygon points="1133.00,', ratio)
            self.assertIn('<polygon points="345.00,', ratio)
            self.assertIn(">20.00</text>", ratio)
            self.assertIn(">0.10 fallback</text>", ratio)
            rows = _table_rows(rendered["cells.md"].decode("utf-8"))
            self.assertEqual(rows[("1", "7^2/gemm/n512", "one-core")][7], "20.0000")
            self.assertEqual(rows[("1", "7^2/gemm/n512", "core-set")][7], "0.1000")

    def test_throughput_status_labels_stay_in_viewport_without_overlap(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_logs(root / "logs", _synthetic_records())
            throughput = self.render(root / "rendered", [logs[name] for name in ("baseline", "product", "closure")])["throughput.svg"].decode("utf-8")
            width, height = map(int, re.search(r'viewBox="0 0 (\d+) (\d+)"', throughput).groups())
            texts = re.findall(r'<text x="([\d.]+)" y="([\d.]+)"([^>]*)>([^<]*)</text>', throughput)
            positions = [(float(x), float(y)) for x, y, _, _ in texts]
            self.assertEqual(len(positions), len(set(positions)))
            for x, y, attributes, text in texts:
                self.assertLessEqual(float(y), height, text)
                if "text-anchor" not in attributes:
                    # Generous 6 px per character upper bound for the 10 px font.
                    self.assertLessEqual(float(x) + 6 * len(text), width, text)
            for status in ("missing", "failed (timeout)", "failed (wrong-output)", "interrupted", "no-reference"):
                self.assertIn(status, throughput)

    def test_shuffled_records_and_repeated_runs_are_byte_identical(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            names = ("baseline", "product", "closure")
            ordered = _write_logs(root / "ordered", _synthetic_records())
            reference = self.render(root / "reference", [ordered[name] for name in names])
            for seed in range(8):
                shuffled = _synthetic_records()
                for records in shuffled.values():
                    random.Random(seed).shuffle(records)
                logs = _write_logs(root / f"shuffled-{seed}", shuffled)
                rendered = self.render(root / f"rendered-{seed}", [logs[name] for name in names])
                self.assertEqual(rendered, reference, seed)
            self.assertEqual(self.render(root / "repeat", [ordered[name] for name in names]), reference)


if __name__ == "__main__":
    unittest.main()
