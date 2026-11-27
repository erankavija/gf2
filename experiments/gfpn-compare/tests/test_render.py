from __future__ import annotations

import hashlib
import json
import random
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
CELLS_SHA256 = "2bfcbfe64bb3981b10ef7ee70c97afd6fc44e22a94f5fc370fe405c35e24f27a"
TORN_APPEND = b'{"event":"unit","unit":'

CELL_64 = {
    "field": "7^2",
    "operation": "gemm",
    "rows": 64,
    "cols": 64,
    "regime": "dense-random",
}
CELL_256 = {**CELL_64, "rows": 256, "cols": 256}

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
        "identity": {},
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
            "identity": {},
        },
    }


def _reuse(cell: dict[str, Any], budget: str) -> dict[str, Any]:
    return {"event": "reuse", "cell": cell, "budget": budget, "identity": {}}


def _synthetic_records() -> dict[str, list[dict[str, Any] | bytes]]:
    baseline_64_one = _unit(
        CELL_64, "one-core", {"gf2": 1000.0, "reference-fast": 1000.0}, "native", 1.0
    )
    return {
        "baseline": [
            _run("baseline"),
            {
                "event": "check",
                "cell": CELL_64,
                "budget": "one-core",
                "check": {"arm": "gf2", "outcome": {"status": "eligible"}},
            },
            {
                "event": "sample",
                "cell": CELL_64,
                "budget": "one-core",
                "sample": {
                    "round": 0,
                    "position": 0,
                    "arm": "gf2",
                    "calls": 1,
                    "total_ns": 1000,
                    "ns_per_call": 1000.0,
                },
            },
            baseline_64_one,
            _reuse(CELL_64, "one-core"),
            _unit(CELL_64, "core-set", {"gf2": 900.0, "reference-fast": 529.4}, "fallback", 1.7),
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
        ],
        "product": [
            _run("product"),
            TORN_APPEND,
            _unit(CELL_64, "one-core", {"gf2": 950.0, "reference-fast": 1000.0}, "native", 0.95),
            _unit(CELL_64, "core-set", {"gf2": 800.0, "reference-fast": 650.0}, "fallback", 1.23),
            _unit(CELL_256, "one-core", {"gf2": 18000.0, "reference-fast": 24000.0}, "native", 0.75),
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


def _write_synthetic_logs(directory: Path) -> dict[str, Path]:
    paths: dict[str, Path] = {}
    for snapshot, records in _synthetic_records().items():
        path = directory / f"{snapshot}.execution.jsonl"
        _write_execution_log(path, records)
        paths[snapshot] = path
    return paths


def _status_by_cell(table: str) -> dict[tuple[str, str, str], str]:
    statuses = {}
    for line in table.splitlines()[2:]:
        fields = [field.strip() for field in line.strip().strip("|").split("|")]
        if len(fields) == 9:
            snapshot, cell, budget, status = fields[:4]
            statuses[(snapshot, cell, budget)] = status
    return statuses


class RenderGoldenTests(unittest.TestCase):
    def render(self, output: Path, logs: list[Path]) -> None:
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

    def test_synthetic_snapshot_goldens_and_statuses(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_synthetic_logs(root / "logs")
            output = root / "rendered"
            self.render(output, [logs[name] for name in ("baseline", "product", "closure")])
            self.assertEqual(sorted(path.name for path in output.iterdir()), sorted(OUTPUT_NAMES))
            for name in OUTPUT_NAMES[:-1]:
                self.assertEqual((output / name).read_bytes(), (FIXTURES / "golden" / name).read_bytes(), name)

            table_bytes = (output / "cells.md").read_bytes()
            self.assertEqual(hashlib.sha256(table_bytes).hexdigest(), CELLS_SHA256)
            statuses = _status_by_cell(table_bytes.decode("utf-8"))
            self.assertEqual(statuses[("product", "7^2/gemm/n256", "core-set")], "missing")
            self.assertEqual(statuses[("closure", "7^2/gemm/n256", "core-set")], "no-reference")
            self.assertEqual(statuses[("baseline", "7^2/gemm/n64", "core-set")], "fallback")
            self.assertEqual(statuses[("baseline", "7^2/gemm/n256", "core-set")], "failed (wrong-output)")
            self.assertEqual(statuses[("closure", "7^2/gemm/n64", "core-set")], "failed (timeout)")
            self.assertEqual(table_bytes.count(b"| baseline |"), 4)
            self.assertEqual(table_bytes.count(b"| product |"), 4)
            self.assertEqual(table_bytes.count(b"| closure |"), 4)

    def test_driver_framing_skips_midstream_torn_append_and_reads_each_event(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            logs = _write_synthetic_logs(Path(temporary))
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

    def test_repeated_snapshot_labels_preserve_both_ordered_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            logs = _write_synthetic_logs(root / "logs")
            output = root / "rendered"
            self.render(output, [logs["baseline"], logs["baseline"]])
            table = (output / "cells.md").read_text(encoding="utf-8")
            self.assertEqual(table.count("| baseline |"), 8)

    def test_shuffled_records_and_repeated_runs_are_byte_identical(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shuffled_logs: list[Path] = []
            for name, records in _synthetic_records().items():
                random.Random(3105).shuffle(records)
                target = root / f"{name}.execution.jsonl"
                _write_execution_log(target, records)
                shuffled_logs.append(target)
            first, second = root / "first", root / "second"
            self.render(first, shuffled_logs)
            self.render(second, shuffled_logs)
            first_bytes = {name: (first / name).read_bytes() for name in OUTPUT_NAMES}
            second_bytes = {name: (second / name).read_bytes() for name in OUTPUT_NAMES}
            self.assertEqual(first_bytes, second_bytes)
            for name in OUTPUT_NAMES[:-1]:
                self.assertEqual(first_bytes[name], (FIXTURES / "golden" / name).read_bytes(), name)
            self.assertEqual(hashlib.sha256(first_bytes["cells.md"]).hexdigest(), CELLS_SHA256)


if __name__ == "__main__":
    unittest.main()
