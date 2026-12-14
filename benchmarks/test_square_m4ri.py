"""Square BitMatrix comparison against the configured M4RI builds."""

from collections import Counter
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from runpy import run_path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch


sweep = run_path(str(Path(__file__).with_name("square-m4ri.py")))


class SquareComparison(unittest.TestCase):
    def test_sweep_crosses_every_build_with_direct_default_and_cutoffs(self):
        builds = sweep["builds"]()
        self.assertEqual(set(builds), {"default", "m4ri-nosse2", "m4ri-l2-256k", "m4ri-l2-1m"})
        for n in (1024, 2048, 4096):
            plan = sweep["candidates"](n)
            for build in builds:
                self.assertEqual([config for label, config in plan if label == build],
                                 ["m4rm", "auto", *[str(2**p) for p in range(6, n.bit_length())]])

    def test_qualifies_inputs_and_product_for_each_candidate_before_timing(self):
        plan = [("default", "auto"), ("default", "64")]
        matrices = sweep["ref"]["check"]["seeded_fixture"]((2, 65, 65, 65, *sweep["SEEDS"]), True)
        expected = [" ".join(map(str, values)) for values in matrices]
        for i in range(3):
            bad = expected.copy()
            bad[i] += " 0"
            read = Mock(side_effect=[expected, expected, bad])
            with self.assertRaisesRegex(ValueError, "default.*64"):
                sweep["qualify"](plan, "rust", Path("/stage"), {"default": "image"}, read)
            self.assertEqual(read.call_count, 3)
            cmd = read.call_args.args[0]
            self.assertIn("--rect-binary-smoke", cmd)
            self.assertEqual(cmd[-4:], ["--rect-config", "auto", "--cutoff", "64"])

    def test_commands_use_matching_seeds_and_string_argv_for_error_reporting(self):
        for label, config in (("gf2", "owned"), ("default", "256")):
            cmd = sweep["command"](label, config, 1024, Path("fieldmatrix_gemm"), Path("stage"))
            self.assertTrue(all(isinstance(arg, str) for arg in cmd))
            for seed in sweep["SEEDS"]:
                self.assertIn(str(seed), cmd)
            with (patch.dict(sweep["ref"]["bounded_read"].__globals__,
                             checked_run=Mock(return_value=(sweep["ref"]["Status"].FAILED, None))),
                  self.assertRaisesRegex(ValueError, "failed")):
                sweep["ref"]["bounded_read"](cmd, 30, None if label == "gf2" else "image")

    def test_selects_fastest_by_median_of_all_rounds(self):
        samples = {("default", "auto"): [1, 21, 22], ("default", "64"): [16, 15, 17]}
        self.assertEqual(sweep["winner"](samples), ("default", "64"))

    def test_staged_image_must_match_label_in_the_manifest(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            entries = []
            for i, label in enumerate(sweep["builds"](), 1):
                digest = f"{i:064x}"
                entries.append(f"{label} {digest}")
                stage = root / label
                stage.mkdir()
                (stage / "image-id.txt").write_text(digest)
            manifest = root / "images.txt"
            manifest.write_text("\n".join(entries))
            self.assertEqual(len(sweep["load_images"](root, manifest)), 4)
            (root / "default/image-id.txt").write_text("0" * 64)
            with self.assertRaisesRegex(ValueError, "default"):
                sweep["load_images"](root, manifest)

    def test_orders_pair_the_measured_winner_in_alternating_order(self):
        calls = []
        chosen = ("m4ri-nosse2", "256")

        def sample(phase, order, rep, route):
            calls.append((phase, order, rep, route))
            if phase == "sweep":
                return 1 if route == chosen else 100
            return 15 if route == chosen else 20

        out = StringIO()
        with redirect_stdout(out):
            sweep["compare"](sample)
        results = list(map(json.loads, out.getvalue().splitlines()))
        self.assertEqual([row["order"] for row in results], [1024, 2048, 4096])
        for row in results:
            n = row["order"]
            self.assertEqual(row["gf2_over_m4ri"], 20 / 15)
            self.assertEqual((row["build"], row["config"]), chosen)
            self.assertEqual(Counter(route for phase, order, _, route in calls
                                     if phase == "sweep" and order == n),
                             dict.fromkeys(sweep["candidates"](n), sweep["ROUNDS"]))
            for i in range(sweep["PAIR_ROUNDS"]):
                pair = [route for phase, order, rep, route in calls
                        if phase == "paired" and order == n and rep == i]
                self.assertEqual(pair if i % 2 == 0 else pair[::-1], [("gf2", "owned"), chosen])

    def test_resume_reuses_completed_call_and_refuses_changed_executable(self):
        run = sweep["run"]
        namespace = run.__globals__
        images = {"default": "abc"}

        def compare(sample):
            for rep in range(2):
                sample("sweep", 1024, rep, ("default", "auto"))

        measure = Mock(side_effect=[10, ValueError("interrupted"), 11])
        with (TemporaryDirectory() as tmp,
              patch.dict(namespace, load_images=Mock(return_value=images), qualify=Mock(),
                         builds=lambda: ["default"], compare=compare, measure=measure),
              patch.dict(sweep["ref"], describe_worker=Mock()),
              patch("signal.signal"), patch("os.sched_getaffinity", return_value={0}),
              patch.dict("os.environ", GF2_BENCH_WINDOW="1")):
            root = Path(tmp)
            (root / "default").mkdir()
            (root / "default/m4ri_bench").write_bytes(b"ref")
            (root / "fieldmatrix_gemm").write_bytes(b"gf2")
            with self.assertRaisesRegex(ValueError, "interrupted"):
                run(root, None, False)
            run(root, None, False)
            log = list(map(json.loads, (root / "square-product.jsonl").read_text().splitlines()))
            self.assertEqual([entry["ns"] for entry in log[1:]], [10, 11])
            self.assertEqual(measure.call_count, 3)
            (root / "fieldmatrix_gemm").write_bytes(b"new")
            sweep["ref"]["executable_digest"].cache_clear()  # A separate row invocation.
            with self.assertRaisesRegex(ValueError, "configuration differs"):
                run(root, None, False)
