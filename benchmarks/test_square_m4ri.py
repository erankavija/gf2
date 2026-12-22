"""Square BitMatrix comparison against the configured M4RI builds on k workers."""

from collections import Counter
from contextlib import nullcontext, redirect_stdout
from io import StringIO
from itertools import product
import json
from pathlib import Path
from runpy import run_path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch


sweep = run_path(str(Path(__file__).with_name("square-m4ri.py")))
CPU = ("gf2", "cpu-backend")
OPERATOR = ("gf2", "operator")
OPENMP = sweep["OPENMP_BUILD"]
SINGLE = {"cpus": [6], "workers": 1, "placement": "one-CCX"}
QUAD = {"cpus": [6, 7, 8, 9], "workers": 4, "placement": "one-CCX"}


def cutoffs(n):
    return [str(2**p) for p in range(6, n.bit_length())]


def fake_sysfs(root, cores, l3_groups):
    """CPU i lies on core cores[i] and in the L3 group l3_groups[i]."""
    cpus = range(len(cores))
    (root / "online").write_text(f"0-{len(cores) - 1}")
    for cpu in cpus:
        (root / f"cpu{cpu}/topology").mkdir(parents=True)
        (root / f"cpu{cpu}/topology/physical_package_id").write_text("0")
        (root / f"cpu{cpu}/topology/core_id").write_text(str(cores[cpu]))
        cache = root / f"cpu{cpu}/cache/index3"
        cache.mkdir(parents=True)
        (cache / "level").write_text("3")
        group = [other for other in cpus if l3_groups[other] == l3_groups[cpu]]
        (cache / "shared_cpu_list").write_text(",".join(map(str, group)))


class SquareComparison(unittest.TestCase):
    def test_one_worker_sweeps_every_build_with_direct_default_and_cutoffs(self):
        builds = sweep["builds"]()
        self.assertEqual(set(builds), {"default", "m4ri-nosse2", "m4ri-l2-256k", "m4ri-l2-1m"})
        for n in (1024, 2048, 4096):
            plan = sweep["candidates"](n)
            for build in builds:
                self.assertEqual([config for label, config in plan if label == build],
                                 ["m4rm", "auto", *cutoffs(n)])

    def test_more_workers_add_the_openmp_build_and_its_multithreaded_entry(self):
        for workers in (2, 4, 6, 12):
            self.assertEqual(sweep["builds"](workers), [*sweep["builds"](), OPENMP])
            for n in (1024, 4096):
                plan = sweep["candidates"](n, workers)
                self.assertEqual(plan[:len(sweep["candidates"](n))], sweep["candidates"](n))
                self.assertEqual([config for label, config in plan if label == OPENMP],
                                 ["m4rm", "auto", *cutoffs(n), "mp", *(f"mp-{c}" for c in cutoffs(n))])

    def test_commands_select_entry_cutoff_and_mode(self):
        stage = Path("stage")
        timed = sweep["command"](OPENMP, "mp-256", 1024, "rust", stage)
        self.assertEqual(timed[0], str(stage / OPENMP / "m4ri_bench"))
        self.assertEqual(timed[-9:], ["--rect-config", "mp", "--cutoff", "256",
                                      "--warmup", "1", "--iters", str(sweep["CALLS"]), "--report-threads"])
        self.assertEqual(sweep["command"]("default", "mp", 64, "rust", stage, "digest")[-3:],
                         ["--rect-config", "mp", "--digest"])
        self.assertEqual(sweep["command"]("default", "512", 64, "rust", stage, "digest")[-5:],
                         ["--rect-config", "auto", "--cutoff", "512", "--digest"])
        self.assertEqual(sweep["command"](*CPU, 2048, "rust", stage, "digest")[1:4],
                         ["--bit-square", "cpu-backend", "2048"])
        self.assertEqual(sweep["command"](*OPERATOR, 2048, "rust", stage, "digest")[-1], "digest")
        self.assertEqual(sweep["command"](*OPERATOR, 2048, "rust", stage)[-1], str(sweep["CALLS"]))

    def test_commands_use_matching_seeds_and_string_argv_for_error_reporting(self):
        for label, config in (CPU, ("default", "256")):
            cmd = sweep["command"](label, config, 1024, Path("fieldmatrix_gemm"), Path("stage"))
            self.assertTrue(all(isinstance(arg, str) for arg in cmd))
            for seed in sweep["SEEDS"]:
                self.assertIn(str(seed), cmd)
            with (patch.dict(sweep["ref"]["bounded_read"].__globals__,
                             checked_run=Mock(return_value=(sweep["ref"]["Status"].FAILED, None))),
                  self.assertRaisesRegex(ValueError, "failed")):
                sweep["ref"]["bounded_read"](cmd, 30, None if label == "gf2" else "image")

    def test_threads_are_held_to_the_configured_count(self):
        observed = sweep["observed_threads"]
        self.assertEqual(observed(CPU, 4, "threads active=5 pool=4 parallel=1 strips=4"),
                         {"active": 5, "pool": 4, "parallel": 1, "strips": 4})
        # A gf2 arm's active and strip counts are recorded at any value; its pool must still be k.
        for arm, active, strips in product((CPU, OPERATOR), (1, 2, 5), (1, 3)):
            line = f"threads active={active} pool=4 parallel=1 strips={strips}"
            self.assertEqual(observed(arm, 4, line),
                             {"active": active, "pool": 4, "parallel": 1, "strips": strips})
        self.assertEqual(observed((OPENMP, "auto"), 6, "threads active=6"), {"active": 6})
        self.assertEqual(observed(("default", "auto"), 6, "threads active=1"), {"active": 1})
        for route, workers, line in (
                (CPU, 4, "threads active=5 pool=1 parallel=1 strips=1"),
                (CPU, 4, "threads active=5 parallel=1 strips=1"),
                (CPU, 1, "threads active=1 pool=1 parallel=0 strips=1"),
                (OPERATOR, 4, "threads active=1 pool=4 parallel=0 strips=1"),
                (OPERATOR, 4, "threads active=1 pool=1 parallel=1 strips=1"),
                (OPERATOR, 4, "threads active=9 pool=12 parallel=1 strips=4"),
                (("gf2", "unlisted"), 4, "threads active=1 pool=4 parallel=1 strips=1"),
                (OPERATOR, 4, "threads active=1 pool=4 strips=1"),
                (CPU, 4, "threads active=5 pool=4 parallel=1"),
                (CPU, 4, "threads active=5 pool=4 parallel=1 strips=0"),
                (OPERATOR, 4, "threads active=5 pool=4 parallel=1 strips=5"),
                ((OPENMP, "mp-256"), 6, "threads active=4"),
                ((OPENMP, "auto"), 2, "threads active=1"),
                (("m4ri-nosse2", "auto"), 2, "threads active=2"),
                (("default", "auto"), 1, "digest 0 0 0"),
                (("default", "auto"), 1, "threads active=x")):
            with self.subTest(route=route, line=line), self.assertRaisesRegex(ValueError, route[0]):
                observed(route, workers, line)

    def test_qualifies_inputs_and_product_for_each_candidate_before_timing(self):
        plan = [("default", "auto"), ("default", "64")]
        matrices = sweep["ref"]["check"]["seeded_fixture"]((2, 65, 65, 65, *sweep["SEEDS"]), True)
        expected = [" ".join(map(str, values)) for values in matrices]
        for i in range(3):
            bad = expected.copy()
            bad[i] += " 0"
            read = Mock(side_effect=[expected, expected, expected, bad])
            with self.assertRaisesRegex(ValueError, "default.*64"):
                sweep["qualify"](plan, 2, "rust", Path("/stage"), {"default": "image"}, read)
            self.assertEqual(read.call_count, 4)
            self.assertEqual([call.args[0][2] for call in read.call_args_list[:2]],
                             ["cpu-backend", "operator"])
            cmd = read.call_args.args[0]
            self.assertIn("--rect-binary-smoke", cmd)
            self.assertEqual(cmd[-4:], ["--rect-config", "auto", "--cutoff", "64"])
            self.assertEqual(read.call_args.kwargs, {"threads": 2})

    def test_order_check_requires_every_route_to_reproduce_the_gf2_digests(self):
        plan = [("default", "auto"), (OPENMP, "mp")]
        same = "digest 1 2 3"

        def reader(*digests, m4ri_active=2):
            outputs = iter(digests)

            def read(cmd, budget, image, threads):
                self.assertEqual((cmd[-1], threads), ("digest" if image is None else "--digest", 2))
                pool = " pool=2 parallel=1 strips=2" if image is None else ""
                active = 1 if image == "single" else m4ri_active
                return [next(outputs), f"threads active={active}{pool}"]
            return read

        images = {"default": "single", OPENMP: "openmp"}
        sweep["check_order"](1024, plan, 2, "rust", Path("s"), images, reader(same, same, same, same))
        with self.assertRaisesRegex(ValueError, "m4ri-openmp"):
            sweep["check_order"](1024, plan, 2, "rust", Path("s"), images,
                                 reader(same, same, same, "digest 1 2 4"))
        with self.assertRaisesRegex(ValueError, "operator"):
            sweep["check_order"](1024, plan, 2, "rust", Path("s"), images,
                                 reader(same, "digest 1 2 4", same, same))
        with self.assertRaisesRegex(ValueError, "observed"):
            sweep["check_order"](1024, plan, 2, "rust", Path("s"), images,
                                 reader(same, same, same, same, m4ri_active=1))

    def test_cpu_sets_take_one_thread_per_core_and_label_cross_l3_sets(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Cores 0-3 on two L3 groups; CPUs 4-7 are their SMT siblings.
            fake_sysfs(root, [0, 1, 2, 3, 0, 1, 2, 3], [0, 0, 1, 1, 0, 0, 1, 1])
            allowed = set(range(8))
            sets = sweep["cpu_sets"](["2", "2-3", "0-3"], allowed, root)
            self.assertEqual([(s["cpus"], s["workers"], s["placement"]) for s in sets],
                             [([2], 1, "one-CCX"), ([2, 3], 2, "one-CCX"), ([0, 1, 2, 3], 4, "cross-CCD")])
            self.assertEqual(sweep["cpu_sets"](None, {0, 1}, root)[0]["cpus"], [0, 1])
            with self.assertRaisesRegex(ValueError, "distinct physical cores"):
                sweep["cpu_sets"](["2,6"], allowed, root)
            with self.assertRaisesRegex(ValueError, "outside"):
                sweep["cpu_sets"](["0-1"], {0}, root)

    def test_arm_configuration_names_routes_claims_and_labels(self):
        arms = {arm.route: arm for arm in sweep["ARMS"]}
        self.assertEqual(arms["cpu-backend"].claim, sweep["Claim"].PARALLEL)
        self.assertEqual(arms["operator"].claim, sweep["Claim"].OBSERVED)
        self.assertEqual(arms["operator"].label, "default operator")
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "arms.tsv"
            path.write_text("# comment\noperator\tparallel\tparallel operator\n")
            arm, = sweep["load_arms"](path)
            self.assertEqual((arm.route, arm.claim.value), ("operator", "parallel"))
            for text in ("operator\tparallel\ta\noperator\tobserved\tb\n", "operator\tpool\ta\n", "# none\n"):
                path.write_text(text)
                with self.subTest(text=text), self.assertRaises(ValueError):
                    sweep["load_arms"](path)

    def test_operator_arm_is_recorded_and_labelled_with_its_route(self):
        """A serial operator at k = 4 is measured, not refused, and its row says so."""
        serial = {"active": 2, "pool": 4, "parallel": 1, "strips": 1}

        def sample(phase, order, cpu_set, rep, route):
            threads = {OPERATOR: serial, CPU: serial | {"strips": 4}}.get(route, {"active": 4})
            return (10 if route[0] == "default" else 20), threads

        out = StringIO()
        with redirect_stdout(out), patch.dict(sweep["compare"].__globals__, ORDERS=(1024,)):
            sweep["compare"](sample, [QUAD], Mock())
        row, = map(json.loads, out.getvalue().splitlines())
        operator = row["gf2"]["operator"]
        self.assertEqual(operator["label"], "default operator, serial route, 1 strips on 4 workers")
        self.assertEqual(operator["threads"], [serial] * sweep["PAIR_ROUNDS"])
        self.assertEqual(operator["gf2_over_m4ri"], 2)

    def test_serial_cpu_backend_cell_is_refused_and_the_run_continues(self):
        """On one strip at k > 1 the CpuBackend measurement of that cell is refused, with
        its reason, whatever the active count; the operator in the same cell and every
        later cell are still measured."""
        def sample(phase, order, cpu_set, rep, route):
            workers = cpu_set["workers"]
            serial = route == CPU and order == 1024
            threads = {"active": workers + 1, "pool": workers, "parallel": 1,
                       "strips": 1 if serial else workers}
            return (10 if route[0] == "default" else 20), threads

        out = StringIO()
        with redirect_stdout(out), patch.dict(sweep["compare"].__globals__, ORDERS=(1024, 2048)):
            sweep["compare"](sample, [SINGLE, QUAD], Mock())
        rows = {(row["order"], row["workers"]): row["gf2"] for row in map(json.loads, out.getvalue().splitlines())}
        self.assertEqual(len(rows), 4)
        refused = rows[1024, 4]["cpu-backend"]
        self.assertEqual(refused["refused"], sweep["SERIAL_AT_POOL"])
        self.assertEqual(refused["label"], "CpuBackend product, 1 strips on 4 workers")
        self.assertNotIn("gf2_over_m4ri", refused)
        self.assertEqual(rows[1024, 4]["operator"]["gf2_over_m4ri"], 2)
        for cell in ((1024, 1), (2048, 1), (2048, 4)):
            self.assertEqual(rows[cell]["cpu-backend"]["gf2_over_m4ri"], 2)
            self.assertEqual(rows[cell]["cpu-backend"]["label"], "CpuBackend product")
            self.assertNotIn("refused", rows[cell]["cpu-backend"])

    def test_partly_used_pool_is_measured_and_labelled_with_its_strip_count(self):
        """With more than one but fewer than k strips a gf2 arm keeps its ratio, and its row
        and the report table name the fewest strips of its paired samples. The active
        count neither refuses nor labels a cell."""
        def sample(phase, order, cpu_set, rep, route):
            strips = {CPU: 3 if rep else 2, OPERATOR: 3}.get(route)
            threads = {"active": 1, "pool": 4, "parallel": 1, "strips": strips} if strips else {"active": 4}
            return (10 if route[0] == "default" else 20), threads

        out = StringIO()
        with redirect_stdout(out), patch.dict(sweep["compare"].__globals__, ORDERS=(2048,)):
            rows = sweep["compare"](sample, [QUAD], Mock())
        row, = map(json.loads, out.getvalue().splitlines())
        self.assertEqual(rows, [row])
        for route, label in (("cpu-backend", "CpuBackend product, 2 strips on 4 workers"),
                             ("operator", "default operator, pool route, 3 strips on 4 workers")):
            self.assertEqual(row["gf2"][route]["label"], label)
            self.assertEqual(row["gf2"][route]["gf2_over_m4ri"], 2)
            self.assertNotIn("refused", row["gf2"][route])
        self.assertEqual([t["strips"] for t in row["gf2"]["cpu-backend"]["threads"]], [2, 3, 3, 3, 3])
        *_, cells = sweep["report_table"](rows).splitlines()
        self.assertIn("20 (CpuBackend product, 2 strips on 4 workers)", cells)
        self.assertIn("20 (default operator, pool route, 3 strips on 4 workers)", cells)

    def test_one_serial_sample_refuses_a_parallel_arm(self):
        def sample(phase, order, cpu_set, rep, route):
            return 20, {"active": 5, "strips": 1 if route == CPU and rep == 2 else 4}

        with redirect_stdout(StringIO()), patch.dict(sweep["compare"].__globals__, ORDERS=(1024,)):
            rows = sweep["compare"](sample, [QUAD], Mock())
        self.assertEqual(rows[0]["gf2"]["cpu-backend"]["refused"], sweep["SERIAL_AT_POOL"])
        self.assertIn(sweep["SERIAL_AT_POOL"], sweep["report_table"](rows))

    def test_strip_label_covers_every_partly_used_pool(self):
        label = sweep["partly_used"]
        self.assertEqual(label(4, 6), "4 strips on 6 workers")
        self.assertEqual(label(1, 6), "1 strips on 6 workers")
        for strips, workers in ((1, 1), (6, 6)):
            with self.subTest(strips=strips, workers=workers):
                self.assertIsNone(label(strips, workers))

    def test_selects_fastest_by_median_of_all_rounds(self):
        samples = {("default", "auto"): [1, 21, 22], ("default", "64"): [16, 15, 17]}
        self.assertEqual(sweep["winner"](samples), ("default", "64"))

    def test_measure_records_threads_and_refuses_a_missing_thread_line(self):
        row = "m4ri,matmul,GF(2),1024,1024,1024,uniform_rect_owned,12648430,500,1e9"
        ok = sweep["ref"]["Status"].OK
        for output, error in ((f"{row}\nthreads active=4\n", None), (f"{row}\n", "thread line"),
                              (f"{row}\nthreads active=1\n", "observed")):
            run = Mock(return_value=(ok, output))
            with self.subTest(output=output), patch.dict(sweep["ref"], checked_run=run):
                with self.assertRaisesRegex(ValueError, error) if error else nullcontext():
                    self.assertEqual(sweep["measure"](1024, (OPENMP, "auto"), 4, "rust", Path("s"),
                                                      {OPENMP: "image"}), (500, {"active": 4}))
                self.assertEqual(run.call_args.kwargs, {"image": "image", "threads": 4})

    def test_staged_image_must_match_label_in_the_manifest(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            entries = []
            labels = sweep["builds"](2)
            for i, label in enumerate(labels, 1):
                digest = f"{i:064x}"
                entries.append(f"{label} {digest}")
                stage = root / label
                stage.mkdir()
                (stage / "image-id.txt").write_text(digest)
            manifest = root / "images.txt"
            manifest.write_text("\n".join(entries))
            self.assertEqual(len(sweep["load_images"](root, manifest, labels)), 5)
            (root / "default/image-id.txt").write_text("0" * 64)
            with self.assertRaisesRegex(ValueError, "default"):
                sweep["load_images"](root, manifest, labels)

    def test_orders_verify_then_pair_the_measured_winner_per_cpu_set(self):
        calls = []
        chosen = {1: ("m4ri-nosse2", "256"), 4: (OPENMP, "mp-512")}

        def sample(phase, order, cpu_set, rep, route):
            calls.append((phase, order, cpu_set["workers"], rep, route))
            best = chosen[cpu_set["workers"]]
            if phase == "sweep":
                return (1 if route == best else 100), {}
            return (15 if route == best else 20), dict.fromkeys(("active", "strips"), cpu_set["workers"])

        verify = Mock(side_effect=lambda order, cpu_set: calls.append(("verify", order, cpu_set["workers"])))
        out = StringIO()
        with redirect_stdout(out):
            sweep["compare"](sample, [SINGLE, QUAD], verify)
        results = list(map(json.loads, out.getvalue().splitlines()))
        self.assertEqual([(row["order"], row["workers"]) for row in results],
                         [(n, k) for n in (1024, 2048, 4096) for k in (1, 4)])
        for row in results:
            n, k = row["order"], row["workers"]
            self.assertEqual((row["build"], row["config"]), chosen[k])
            self.assertEqual(row["paired_m4ri_ns"], 15)
            self.assertEqual(row["gf2"]["cpu-backend"]["label"], "CpuBackend product")
            self.assertEqual(row["gf2"]["operator"]["label"],
                             "default operator, " + ("serial route" if k == 1 else "pool route"))
            self.assertEqual(row["m4ri_threads"]["meaning"], sweep["M4RI_THREADS"])
            self.assertEqual("busy_sections_max" in row["m4ri_threads"], chosen[k][1].startswith("mp"))
            for arm in sweep["ARMS"]:
                gf2 = row["gf2"][arm.route]
                self.assertEqual(gf2["features"], "parallel,test-support")
                self.assertEqual(gf2["gf2_over_m4ri"], 20 / 15)
                self.assertEqual(gf2["threads"], [{"active": k, "strips": k}] * sweep["PAIR_ROUNDS"])
            self.assertEqual(row["placement"], "one-CCX")
            cell = [call for call in calls if call[1:3] == (n, k)]
            self.assertEqual(cell[0], ("verify", n, k))
            self.assertEqual(Counter(call[4] for call in cell if call[0] == "sweep"),
                             dict.fromkeys(sweep["candidates"](n, k), sweep["ROUNDS"]))
            for i in range(sweep["PAIR_ROUNDS"]):
                pair = [call[4] for call in cell if call[0] == "paired" and call[3] == i]
                self.assertEqual(pair if i % 2 == 0 else pair[::-1], [CPU, OPERATOR, chosen[k]])

    def test_each_invocation_measures_the_whole_grid_in_its_own_log(self):
        """An interrupted row never resumes: the rerun remeasures every cell in a new log."""
        run = sweep["run"]
        namespace = run.__globals__
        images = {"default": "abc"}

        def compare(sample, sets, verify):
            for cpu_set in sets:
                for rep in range(2):
                    sample("sweep", 1024, cpu_set, rep, ("default", "auto"))
            return []

        measure = Mock(side_effect=[(10, {"active": 1}), ValueError("interrupted"),
                                    *[(11, {"active": 1})] * 4])
        with (TemporaryDirectory() as tmp,
              patch.dict(namespace, load_images=Mock(return_value=images), qualify=Mock(),
                         cpu_sets=Mock(return_value=[SINGLE, QUAD]), builds=lambda workers=1: ["default"],
                         compare=compare, measure=measure, pinned=lambda cpus: nullcontext()),
              patch.dict(sweep["ref"], describe_worker=Mock()),
              patch("signal.signal"), redirect_stdout(StringIO())):
            root = Path(tmp)
            (root / "default").mkdir()
            (root / "default/m4ri_bench").write_bytes(b"ref")
            (root / "fieldmatrix_gemm").write_bytes(b"gf2")
            with self.assertRaisesRegex(ValueError, "interrupted"):
                run(root, None, False)
            run(root, None, False)
            logs = sorted(root.glob("square-product-*.jsonl"), key=lambda path: path.stat().st_mtime_ns)
            self.assertEqual(len(logs), 2)
            first, second = ([json.loads(line) for line in path.read_text().splitlines()] for path in logs)
            self.assertNotEqual(first[0]["invocation"], second[0]["invocation"])
            self.assertEqual(len(first), 2)
            # The rerun measured the one-worker and four-worker cells again, all under one header.
            self.assertEqual([entry["key"][2] for entry in second[1:]], ["6", "6", "6-9", "6-9"])
            self.assertEqual(measure.call_count, 6)

    def test_log_labels_each_gf2_sample_of_a_partly_used_pool_and_the_run_ends_with_the_table(self):
        def compare(sample, sets, verify):
            for route in (CPU, OPERATOR, (OPENMP, "mp")):
                sample("paired", 2048, QUAD, 0, route)
            return []

        measure = Mock(side_effect=[(20, {"active": 5, "strips": 3}), (20, {"active": 3, "strips": 4}),
                                    (10, {"active": 3})])
        out = StringIO()
        with (TemporaryDirectory() as tmp,
              patch.dict(sweep["run"].__globals__, load_images=Mock(return_value={}), qualify=Mock(),
                         cpu_sets=Mock(return_value=[QUAD]), builds=lambda workers=1: [],
                         compare=compare, measure=measure, report_table=Mock(return_value="the table"),
                         pinned=lambda cpus: nullcontext()),
              patch.dict(sweep["ref"], describe_worker=Mock()),
              patch("signal.signal"), redirect_stdout(out)):
            root = Path(tmp)
            (root / "fieldmatrix_gemm").write_bytes(b"gf2")
            sweep["run"](root, None, False)
            log, = root.glob("square-product-*.jsonl")
            header, *samples = map(json.loads, log.read_text().splitlines())
        self.assertEqual(header["gf2_features"], "parallel,test-support")
        self.assertEqual(header["gf2_caller"], "main thread, outside the Rayon pool")
        self.assertEqual([entry.get("label") for entry in samples], ["3 strips on 4 workers", None, None])
        self.assertEqual(out.getvalue().splitlines()[-1], "the table")

    def test_quick_check_takes_each_worker_count_on_the_whole_affinity(self):
        sets = sweep["quick_sets"]([1, 2, 12], {0, 1, 12})
        self.assertEqual([(s["cpus"], s["workers"]) for s in sets], [([0, 1, 12], k) for k in (1, 2, 12)])
        qualify, check = Mock(), Mock()
        with patch.dict(sweep["run"].__globals__, load_images=Mock(return_value={}), qualify=qualify,
                        check_order=check, pinned=lambda cpus: nullcontext()), patch("signal.signal"), \
                patch("os.sched_getaffinity", return_value={0, 1}):
            sweep["run"](Path("stage"), None, False, None, [1, 12])
        self.assertEqual([call.args[:3:2] for call in check.call_args_list], [(1024, 1), (1024, 12)])
        self.assertEqual(qualify.call_count, 2)


if __name__ == "__main__":
    unittest.main()
