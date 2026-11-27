from __future__ import annotations

import json
import random
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
GRID = ROOT / "experiments/gfpn-compare/tests/fixtures/render/grid.json"
RENDERER = ROOT / "experiments/gfpn-compare/render.py"
OUTPUTS = ("ratio.svg", "throughput.svg", "progress.svg", "cells.md")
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


def render(output: Path, paths: list[Path]) -> dict[str, bytes]:
    subprocess.run([sys.executable, "-B", str(RENDERER), "--grid", str(GRID), "--out", str(output), *map(str, paths)],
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
            self.assertIn("0.10 fallback", outputs["ratio.svg"].decode())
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


if __name__ == "__main__":
    unittest.main()
