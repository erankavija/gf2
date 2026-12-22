"""Outcomes of build-triples.py run with scripted driver calls."""
import importlib.util
import json
import subprocess
import time
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock

_SPEC = importlib.util.spec_from_file_location(
    "build_triples", Path(__file__).with_name("build-triples.py"))
triples = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(triples)

EVEN = [100.0] * 5


class Run(unittest.TestCase):
    def run_jobs(self, calls, *, jobs="cand\tflint\tcell-1\tdriver\t--n 8\n", prior=()):
        """Runs one job; `calls` are scripted in call order."""
        calls = iter(calls)

        def call(*_, **_options):
            result = next(calls)
            if isinstance(result, Exception):
                raise result
            return result

        with TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "images.txt").write_text("default aaa\ncand bbb\n")
            (tmp / "jobs.tsv").write_text(jobs)
            out = tmp / "out.jsonl"
            out.write_text("".join(json.dumps(record) + "\n" for record in prior))
            with mock.patch.object(triples, "calls", call), \
                    mock.patch.object(time, "time", lambda: 0), \
                    mock.patch("builtins.print") as printed:
                rc = triples.run(tmp, tmp / "images.txt", 10, tmp / "jobs.tsv", out, 3600)
            records = [json.loads(line) for line in out.read_text().splitlines()]
            lines = [" ".join(map(str, c.args)) for c in printed.call_args_list]
        return rc, records, lines

    def test_valid_triple_exits_zero(self):
        rc, records, _ = self.run_jobs([EVEN, EVEN, EVEN])
        self.assertEqual(rc, 0)
        self.assertEqual(records[0]["ratio"], 1.0)
        self.assertNotIn("void", records[0])

    def test_triple_row_resume_skips_completed_cells_and_numbers_retries(self):
        jobs = "cand\tflint\tcell-1\tdriver\t--n 8\ncand\tflint\tcell-2\tdriver\t--n 8\n"
        prior = [{"candidate": "cand", "cell": "cell-1", "attempt": 1, "ratio": 1.0},
                 {"candidate": "cand", "cell": "cell-2", "attempt": 1, "void": "pinned gap"}]
        rc, records, _ = self.run_jobs([EVEN, EVEN, EVEN], jobs=jobs, prior=prior)
        self.assertEqual(rc, 0)
        self.assertEqual([(r["cell"], r["attempt"]) for r in records[2:]], [("cell-2", 2)])

    def test_driver_error_exits_one_and_lists_the_cell(self):
        rc, records, lines = self.run_jobs([RuntimeError("rc=1")])
        self.assertEqual(rc, 1)
        self.assertIn("error", records[0])
        self.assertTrue(any("unresolved cand cell-1: driver error" in line for line in lines))

    def test_every_attempt_void_exits_one(self):
        slow = [110.0] * 5
        rc, records, lines = self.run_jobs([EVEN, EVEN, slow] * 3)
        self.assertEqual(rc, 1)
        self.assertEqual([r["void"] for r in records], ["pinned gap"] * 3)
        self.assertTrue(any("all 3 attempts void" in line for line in lines))

    def test_budget_exceeded_excludes_the_cell(self):
        rc, records, _ = self.run_jobs([triples.Exceeded("over budget")])
        self.assertEqual(rc, 0)
        self.assertEqual(records[0]["excluded"], "over budget")

    def test_dec02_records_an_expiry_and_a_median_on_the_same_cell(self):
        rc, records, _ = self.run_jobs(
            [[None], [10, 50, 20, 40, 30]],
            jobs="default cand\tflint\tcell-1\tdriver\t--n 8\tdec-02\n",
        )
        self.assertEqual(rc, 0)
        record, = records
        self.assertEqual(record["budget_s"], 600)
        self.assertEqual(record["builds"]["default"], {"status": "expired", "times_ns": [None]})
        self.assertEqual(record["builds"]["cand"],
                         {"status": "timed", "times_ns": [10, 50, 20, 40, 30], "median_ns": 30})
        self.assertNotIn("void", record)
        self.assertNotIn("error", record)

    def test_deadline_then_resume_skips_the_completed_expiry(self):
        with TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            images, jobs, out = (tmp / name for name in ("images.txt", "jobs.tsv", "out.jsonl"))
            images.write_text("default aaa\n")
            jobs.write_text("default\tntl\tcell-1\tdriver\t--n 8\tdec-02\n"
                            "default\tntl\tcell-2\tdriver\t--n 8\tfive\n")
            now = 0

            results = iter([[None], EVEN])

            def call(*_, **_options):
                nonlocal now
                now += 2
                return next(results)

            with mock.patch.object(triples, "calls", side_effect=call) as calls, \
                    mock.patch.object(time, "time", lambda: now), redirect_stdout(StringIO()) as output:
                self.assertEqual(triples.run(tmp, images, 10, jobs, out, 1), 3)
                self.assertIn("remaining default cell-2", output.getvalue())
                self.assertEqual(calls.call_count, 1)
                self.assertEqual(triples.run(tmp, images, 10, jobs, out, 100), 0)
                self.assertEqual(calls.call_count, 2)
            first, second = map(json.loads, out.read_text().splitlines())
            self.assertEqual((first["cell"], second["cell"]), ("cell-1", "cell-2"))
            self.assertEqual(second["builds"]["default"]["median_ns"], 100)


class Jobs(unittest.TestCase):
    def job_list(self, row, commands):
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            listing = Path(tmp) / "dense.txt"
            listing.write_text("\n".join(commands))
            triples.jobs(Path(__file__).with_name("build-triples.tsv"), row, [listing])
            return {(cell.removesuffix(" 4096"), rule): builds.split()
                    for builds, _, cell, _, _, rule in
                    (line.split("\t") for line in output.getvalue().splitlines())}

    def test_r2_uses_the_two_call_rules_on_the_stewards_cells(self):
        commands = [f"/stage/ntl_bench --dense-cell charpoly {field} 4096 --seed 80 # excluded"
                    for field in (7, 251, 65521, 2147483647)]
        commands += [f"/stage/ntl_bench --dense-cell {op} 4295000729 4096 --seed 80"
                     for op in ("ref", "invert", "solve")]
        self.assertEqual(self.job_list("r2", commands), {
            ("ntl/charpoly 7", "dec-02"): ["default"],
            ("ntl/charpoly 251", "dec-02"): ["default"],
            ("ntl/charpoly 65521", "dec-02"): ["default", "ntl-o3"],
            ("ntl/charpoly 2147483647", "dec-02"): ["default", "ntl-avx-fft"],
            ("ntl/ref 4295000729", "five"): ["default", "ntl-o3"],
            ("ntl/invert 4295000729", "five"): ["default", "ntl-o3"],
            ("ntl/solve 4295000729", "five"): ["default", "ntl-o3"],
        })

    def test_r3_covers_only_d1_flint_fields_and_candidates(self):
        commands = [f"/stage/flint_bench --dense-cell {op} {field} 4096 --seed 80 # excluded"
                    for op in ("charpoly", "minpoly") for field in (7, 251, 65521, 2147483647)]
        builds = {}
        for label, library, field in triples.spec_rows(Path(__file__).with_name("build-triples.tsv"), "d1"):
            if library == "flint":
                builds.setdefault(field, ["default"]).append(label)
        self.assertEqual(self.job_list("r3", commands), {
            (f"flint/{op} {field}", "dec-02"): labels
            for field, labels in builds.items() for op in ("charpoly", "minpoly")
        })

    def test_dec02_selects_a_cell_that_left_the_expiry_exclusions(self):
        commands = [f"/stage/flint_bench --dense-cell charpoly {field} 4096 --seed 80 # excluded"
                    for field in (7, 65521, 2147483647)]
        commands += [f"/stage/flint_bench --dense-cell minpoly {field} 4096 --seed 80"
                     for field in (7, 65521, 2147483647)]
        commands.append("/stage/flint_bench --dense-cell rref 7 4096 --seed 80")
        jobs = self.job_list("r3", commands)
        self.assertEqual({cell for cell, _ in jobs},
                         {f"flint/{op} {field}" for op in ("charpoly", "minpoly")
                          for field in (7, 65521, 2147483647)})
        self.assertEqual({rule for _, rule in jobs}, {"dec-02"})

    def test_fifth_column_fgemm_selects_the_dense_product_and_not_rectangles(self):
        commands = [
            "/stage/flint_bench --rect 2147483647 1024 1024 8 1 2 --rect-config auto --warmup 1 --iters 1",
            "/stage/flint_bench --dense-cell fgemm 2147483647 4096 --seed 80",
            "/stage/flint_bench --dense-cell rref 2147483647 4096 --seed 80",
        ]
        with TemporaryDirectory() as tmp, redirect_stdout(StringIO()) as output:
            tmp = Path(tmp)
            (tmp / "spec.tsv").write_text("x\tcand\tflint\t2147483647\tfgemm\n")
            (tmp / "dense.txt").write_text("\n".join(commands))
            triples.jobs(tmp / "spec.tsv", "x", [tmp / "dense.txt"])
        self.assertEqual(output.getvalue().splitlines(), [
            "default cand\tflint\tflint/fgemm 2147483647 4096\tflint_bench\t"
            "--dense-cell fgemm 2147483647 4096 --seed 80\tfive",
        ])


class Calls(unittest.TestCase):
    def run_calls(self, rule, returncodes, *, timeout_diagnostic=False):
        """Run the actual container shell loop with a scripted timeout command."""
        with TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            trace = tmp / "trace"
            command = tmp / "timeout"
            cases = "\n".join(f"{i}) exit {rc} ;;" for i, rc in enumerate(returncodes, 1) if rc)
            diagnostic = "echo \"timeout: sending signal TERM to command 'driver'\" >&2\n" if timeout_diagnostic else ""
            command.write_text(
                f"#!/bin/sh\necho \"$4\" >> '{trace}'\n{diagnostic}"
                f"case $(wc -l < '{trace}') in\n{cases}\nesac\n"
                "echo a,b,c,d,e,f,g,h,100,j\n"
            )
            command.chmod(0o755)
            run = subprocess.run

            def container(argv, **kwargs):
                shell = argv.index("-c")
                self.assertEqual(argv[shell - 1], "aaa")
                return run(["/bin/sh", "-c", argv[shell + 1].replace("/usr/bin/timeout", str(command)),
                            *argv[shell + 2:]], **kwargs)

            with mock.patch.object(triples.subprocess, "run", side_effect=container) as mocked:
                times = triples.calls(tmp, {"default": "aaa"}, "default", 10, "driver",
                                      ["--n", "8"], rule=triples.CallRule(rule))
            self.assertEqual(mocked.call_count, 1)
            return times, trace.read_text().splitlines()

    def test_dec02_stops_after_first_expiry(self):
        self.assertEqual(self.run_calls("dec-02", [124]), ([None], ["600"]))

    def test_reported_timeout_kill_is_distinct_from_driver_failure(self):
        self.assertEqual(self.run_calls("dec-02", [137], timeout_diagnostic=True), ([None], ["600"]))
        with self.assertRaisesRegex(RuntimeError, "rc=137"):
            self.run_calls("dec-02", [137])

    def test_dec02_completion_runs_five_calls(self):
        self.assertEqual(self.run_calls("dec-02", []), ([100] * 5, ["600"] * 5))

    def test_dec02_later_expiry_keeps_running(self):
        self.assertEqual(self.run_calls("dec-02", [0, 124]),
                         ([100, None, 100, 100, 100], ["600"] * 5))

    def test_plain_five_runs_all_calls_even_after_expiry(self):
        self.assertEqual(self.run_calls("five", [124]), ([None, 100, 100, 100, 100], ["600"] * 5))


if __name__ == "__main__":
    unittest.main()
