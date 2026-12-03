"""Outcomes of build-triples.py run with scripted driver calls and host load."""
import importlib.util
import json
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock

_SPEC = importlib.util.spec_from_file_location(
    "build_triples", Path(__file__).with_name("build-triples.py"))
triples = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(triples)

QUIET = (0.5, [])
LOADED = (9.0, [])
EVEN = [100.0] * 5


class Run(unittest.TestCase):
    def run_jobs(self, calls, loads):
        """Runs one job; `calls` and `loads` are scripted in call order."""
        calls, loads = iter(calls), iter(loads)

        def call(*_):
            result = next(calls)
            if isinstance(result, Exception):
                raise result
            return result

        with TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "images.txt").write_text("default aaa\ncand bbb\n")
            (tmp / "jobs.tsv").write_text("cand\tflint\tcell-1\tdriver\t--n 8\n")
            out = tmp / "out.jsonl"
            with mock.patch.object(triples, "calls", call), \
                    mock.patch.object(triples, "quiet", lambda: next(loads)), \
                    mock.patch.object(triples, "CELL_WAIT", 0), \
                    mock.patch.object(time, "sleep"), \
                    mock.patch("builtins.print") as printed:
                rc = triples.run(tmp, tmp / "images.txt", 10, tmp / "jobs.tsv", out,
                                 int(time.time()) + 3600)
            records = [json.loads(line) for line in out.read_text().splitlines()]
            lines = [" ".join(map(str, c.args)) for c in printed.call_args_list]
        return rc, records, lines

    def test_valid_triple_exits_zero(self):
        rc, records, _ = self.run_jobs([EVEN, EVEN, EVEN], [QUIET, QUIET])
        self.assertEqual(rc, 0)
        self.assertEqual(records[0]["ratio"], 1.0)
        self.assertNotIn("void", records[0])

    def test_driver_error_exits_one_and_lists_the_cell(self):
        rc, records, lines = self.run_jobs([RuntimeError("rc=1")], [QUIET])
        self.assertEqual(rc, 1)
        self.assertIn("error", records[0])
        self.assertTrue(any("unresolved cand cell-1: driver error" in line for line in lines))

    def test_every_attempt_void_exits_one(self):
        slow = [110.0] * 5
        rc, records, lines = self.run_jobs([EVEN, EVEN, slow] * 3, [QUIET, QUIET] * 3)
        self.assertEqual(rc, 1)
        self.assertEqual([r["void"] for r in records], ["pinned gap"] * 3)
        self.assertTrue(any("all 3 attempts void" in line for line in lines))

    def test_budget_exceeded_after_a_loaded_start_is_void_and_retried(self):
        exceeded = triples.Exceeded("a call exceeded the cell budget")
        rc, records, _ = self.run_jobs([exceeded, EVEN, EVEN, EVEN], [LOADED, QUIET, QUIET])
        self.assertEqual(rc, 0)
        self.assertEqual(records[0]["void"], "load or build at start")
        self.assertNotIn("excluded", records[0])
        self.assertNotIn("void", records[1])

    def test_budget_exceeded_on_a_quiet_host_excludes_the_cell(self):
        rc, records, _ = self.run_jobs([triples.Exceeded("over budget")], [QUIET, QUIET])
        self.assertEqual(rc, 0)
        self.assertEqual(records[0]["excluded"], "over budget")

    def test_budget_exceeded_with_load_at_the_end_is_void_and_retried(self):
        exceeded = triples.Exceeded("over budget")
        rc, records, _ = self.run_jobs([exceeded, EVEN, EVEN, EVEN], [QUIET, LOADED, QUIET, QUIET])
        self.assertEqual(rc, 0)
        self.assertEqual(records[0]["void"], "load or build at end")
        self.assertNotIn("excluded", records[0])
        self.assertNotIn("void", records[1])

    def test_loaded_host_on_every_attempt_lists_the_current_cell(self):
        rc, _, lines = self.run_jobs([EVEN] * 9, [LOADED, LOADED] * 3)
        self.assertEqual(rc, 3)
        self.assertTrue(any("1 cells remain" in line for line in lines))
        self.assertTrue(any("remaining cand cell-1" in line for line in lines))


if __name__ == "__main__":
    unittest.main()
