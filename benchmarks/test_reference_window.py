"""Unit tests for the reference plan, plus optional pinned native seed witnesses."""

import importlib.util
from collections import Counter
import csv
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "reference_window", Path(__file__).with_name("reference-window.py")
)
window = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = window
spec.loader.exec_module(window)
FieldFamily = window.FieldFamily
Library = window.Library
Mode = window.Mode
Operation = window.Operation
Route = window.Route
Status = window.Status
DenseNote = window.DenseNote


class ReferencePlan(unittest.TestCase):
    def test_denominator_map_parses_only_plannable_reference_cells(self):
        denominators = window.load_denominators()
        self.assertEqual(denominators, window.DENOMINATORS)

        plannable = set()
        for library, fields in window.DEFAULT_GRID.dense.items():
            for field_id, operations in fields.items():
                field = window.dense_field(library, field_id)
                for operation in operations:
                    plannable.add((library, operation, field, (4096, 4096, 4096)))
        for family, fields in window.DEFAULT_GRID.rectangles.items():
            shapes = window.check["paired_shapes"](fields)
            if family is FieldFamily.BINARY:
                shapes |= window.BINARY_SQUARES
            for field_id, m, k, n in shapes:
                _, _, libraries = fields[field_id]
                for library in libraries:
                    plannable.add((library, Operation.FGEMM, window.field_key(field_id, family), (m, k, n)))

        self.assertTrue(denominators)
        for key in denominators:
            with self.subTest(key=key):
                self.assertIsInstance(key[0], Library)
                self.assertIsInstance(key[1], Operation)
                self.assertIsInstance(key[2], window.Field)
                self.assertIsInstance(denominators[key], window.Denominator)
                self.assertIn(key, plannable)

    def test_denominator_build_uses_candidate_pinned_absent_and_none_states(self):
        shape = (4096, 4096, 4096)
        def cell(library, operation, field_id):
            field = window.dense_field(library, field_id)
            return window.Cell(library, operation, field, shape, 80, (), window.NATIVE_ROUTE)

        build = window.denominator_build
        own = build(cell(Library.FLINT, Operation.RREF, 7))
        self.assertIs(own.kind, window.BuildKind.CANDIDATE)
        self.assertIs(own.candidate, window.Candidate("flint-own"))
        self.assertEqual(str(own), "flint-own")
        pinned = build(cell(Library.FLINT, Operation.INVERT, 2147483647))
        self.assertEqual(pinned, window.PINNED_BUILD)
        self.assertEqual(str(pinned), "pinned")
        self.assertEqual(build(cell(Library.LINBOX, Operation.REF, 251)), window.PINNED_BUILD)
        none = build(cell(Library.FLINT, Operation.CHARPOLY, 65521))
        self.assertEqual(none, window.Denominator(window.BuildKind.NONE))
        self.assertEqual(str(none), "none")

    def test_denominator_vocabulary_comes_from_build_triples_and_refuses_unknown_names(self):
        with self.assertRaisesRegex(ValueError, "unknown denominator build 'no-such-build'"):
            window.Denominator.parse("no-such-build")
        with self.assertRaises(ValueError):
            window.Denominator(window.BuildKind.CANDIDATE)
        with self.assertRaisesRegex(ValueError, "invalid denominator field"):
            window.parse_denominator_key("flint", "rref", "GF(7)", "4096")

    def test_plan_cell_comments_end_with_denominator_for_normal_and_excluded_cells(self):
        shape = (4096, 4096, 4096)
        normal = window.Cell(Library.FLINT, Operation.RREF, window.dense_field(Library.FLINT, 7),
                             shape, 80, (), window.NATIVE_ROUTE)
        excluded = window.Cell(Library.FLINT, Operation.CHARPOLY,
                               window.dense_field(Library.FLINT, 65521), shape, 80, (), window.NATIVE_ROUTE)
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_plan([], [normal, excluded], 30, "image")
        comments = [line for line in output.getvalue().splitlines() if line.startswith("# flint/")]
        self.assertIn(f"# {normal.identity} budget_s=30 denominator=flint-own", comments)
        excluded_line = next(line for line in comments if excluded.identity in line)
        self.assertIn(" excluded: ", excluded_line)
        self.assertTrue(excluded_line.endswith(" denominator=none"))

    def test_measurement_csv_projects_denominator_and_leaves_gf2_empty(self):
        field = window.dense_field(Library.FLINT, 7)
        reference = window.Cell(Library.FLINT, Operation.RREF, field, (4096,) * 3, 80, (), window.NATIVE_ROUTE)
        gf2 = window.Cell(Library.GF2, Operation.RREF, field, (4096,) * 3, 80, (), window.OWNED_ROUTE)
        with patch("sys.stdout", new_callable=StringIO) as output:
            writer = window.result_writer("image")
            window.write_result(writer, reference, 30, "image", Status.OK, [123])
            window.write_result(writer, gf2, 30, "image", Status.OK, [456])
        rows = list(csv.DictReader(line for line in output.getvalue().splitlines() if not line.startswith("#")))
        self.assertEqual(rows[0]["denominator_build"], "flint-own")
        self.assertEqual(rows[1]["denominator_build"], "")

    def test_pinned_rectangle_plan_checks_full_staged_grid(self):
        family = FieldFamily.PRIME
        lines, descriptors = [], []
        for field_family, fields in (
            (family, {p: window.PRIME[p] for p in (7, 31)}),
            (FieldFamily.BINARY, window.BINARY),
        ):
            for modulus, (criterion, label, libraries) in fields.items():
                for width in (8, 32):
                    lines.extend((
                        f"# gf2/fgemm {label} (1024, 1024, {width}) owned budget_s=30",
                        f"fieldmatrix_gemm '^gemm_rect/{criterion}/{criterion}/1024x1024x{width}$' --bench --noplot",
                    ))
                    for library in libraries:
                        lines.extend((
                            f"# {library.value}/fgemm {label} (1024, 1024, {width}) auto budget_s=30",
                            f"{library.value}_bench {field_family.value} {modulus} 1024 1024 {width} 1 2 "
                            "--rect-config auto --warmup 1 --iters 1",
                        ))
                    if field_family is family:
                        descriptors.append(f"{modulus},1024,1024,{width},1,2")

        with TemporaryDirectory() as directory:
            path = Path(directory) / "rect-list.txt"
            path.write_text("\n".join(lines))
            grid = window.read_pinned_grid(path)

        self.assertEqual(set(grid.dense[Library.FLINT]), {7})
        self.assertEqual(set(grid.dense[Library.NTL]), {7, 0x100008299})
        self.assertEqual(set(grid.dense[Library.FFLAS]), {7, 31})
        for listing, valid in (
            (descriptors, True),
            ([*descriptors, "1000003,1024,1024,8,1,2", "1000003,1024,1024,32,1,2"], False),
            (descriptors[2:], False),
            ([*descriptors[:-1], descriptors[0]], False),
            ([*descriptors[:-1], descriptors[-1].replace(",1,2", ",2,1")], False),
        ):
            with self.subTest(listing=listing):
                def check():
                    return window.check["grid"]("rust", family, lambda *_: listing,
                                                fields=grid.rectangles[family],
                                                paired=grid.paired[family])

                if valid:
                    self.assertEqual(len(check()), len(descriptors))
                else:
                    with self.assertRaisesRegex(ValueError, "unexpected paired grid"):
                        check()

    def test_reference_primes_cover_generic_bands_and_preserve_gf31_scope(self):
        primes = window.PRIME
        self.assertTrue(any(2**16 < p < 2**24 for p in primes))
        self.assertTrue(any(2**24 < p < 2**32 and p != 2**31 - 1 for p in primes))
        self.assertEqual(primes[31][2], (Library.FFLAS,))
        for library, operations in window.DENSE.items():
            if library in (Library.FLINT, Library.LINBOX, Library.NTL):
                self.assertNotIn(31, operations)

    def test_legacy_comparison_names_and_native_seed_salts(self):
        actual = {row.modulus: (row.criterion, row.label, row.seed_salt) for row in window.check["PRIMES"]}
        for modulus, criterion, label, salt in (
            (7, "Fp_7", "GF(7)", 0x33), (31, "Fp_31", "GF(31)", 0x44),
            (251, "Fp_251", "GF(251)", 0x22), (65521, "Fp_65521", "GF(65521)", 0x11),
            (2147483647, "Fp_M31", "GF(2^31-1)", 0),
        ):
            self.assertEqual(actual[modulus], (criterion, label, salt))

    def test_prime_eligibility_lists_every_native_reference(self):
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_prime_eligibility()
        rows = list(csv.DictReader(output.getvalue().splitlines()))
        by_key = {(int(row["prime"]), Library(row["library"])): row["operations"] for row in rows}
        self.assertEqual(len(rows), len(window.PRIME) * len(window.DENSE))
        for prime, (_, _, rectangles) in window.PRIME.items():
            for library, dense in window.DENSE.items():
                expected = [Operation.FGEMM] if library in rectangles else []
                if library not in (Library.M4RI, Library.M4RIE):
                    expected.extend(op for op in dense.get(prime, ()) if op not in expected)
                self.assertEqual(by_key[prime, library], " ".join(op.value for op in expected) or "unsupported")

    def test_prime_and_binary_dense_ids_remain_distinct(self):
        field_id = 0x13
        prime = window.Field("GF(19)", field_id, FieldFamily.PRIME)
        binary = window.field_key(field_id, FieldFamily.BINARY)
        with patch.dict(window.PRIME, {field_id: ("Fp_19", prime.label, (Library.FFLAS,))}):
            self.assertEqual(window.dense_field(Library.FFLAS, field_id), prime)
            self.assertEqual(window.dense_field(Library.M4RIE, field_id), binary)
            self.assertEqual(window.dense_argument(prime), "19")
            self.assertEqual(window.dense_argument(binary), "0x13")

    def test_dense_oracle_uses_the_planned_field_family(self):
        prime = window.Field("GF(19)", 19, FieldFamily.PRIME)
        binary = window.field_key(0x13, FieldFamily.BINARY)
        binary32 = window.field_key(0x100008299, FieldFamily.BINARY)
        expected = {prime: Library.FFLAS, binary: Library.M4RIE, binary32: Library.NTL}
        with patch.dict(window.DENSE[Library.NTL], {19: (Operation.INVERT,)}), patch.dict(
            window.DEFAULT_GRID.gf2_dense, {prime: (Operation.INVERT,)}
        ), patch.dict(window.PRIME, {19: ("Fp_19", prime.label, (Library.FFLAS, Library.NTL))}):
            plan = window.plan_dense(dict.fromkeys(window.DENSE), 80, 60, "image",
                                     lambda lib, op, field: field in expected and op is Operation.INVERT,
                                     gf2="fieldmatrix_dense")
            self.assertEqual({cell.field: window.dense_oracle(cell) for cell in plan}, expected)

    def test_tables_start_with_pinned_build_configuration(self):
        for write in (
            lambda: window.print_plan([], [], 30, "image"),
            lambda: window.result_writer("image"),
        ):
            with self.subTest(write=write), patch("sys.stdout", new_callable=StringIO) as output:
                write()
                first, *rows = output.getvalue().splitlines()
                self.assertIn("against the pinned build (image image, Containerfile)", first)
                configuration = {row.split()[1]: row for row in rows if row.startswith("# ")}
                self.assertEqual(
                    set(configuration), {"givaro", "fflas-ffpack", "flint", "linbox", "m4ri", "m4rie", "ntl", "gmp"},
                )
                self.assertIn("Debian package libgmp-dev", configuration.pop("gmp"))
                ntl = configuration.pop("ntl")
                self.assertIn("CXXFLAGS='NTL defaults'", ntl)
                self.assertIn("configure='PREFIX=/usr/local SHARED=on NTL_GMP_LIP=on'", ntl)
                for row in configuration.values():
                    self.assertIn("-march=native", row)
                    self.assertIn("configure=", row)
                    self.assertIn("BLAS=", row)
                self.assertIn("BLAS='OpenBLAS ", configuration["fflas-ffpack"])
                self.assertIn("BLAS='none'", configuration["flint"])

    def test_candidate_build_states_its_arguments_and_effective_flags(self):
        build = window.default_build() | {
            "FLINT_CONFIGURE_OPTIONS": "--with-blas", "FLINT_OWN_FLAGS": "1",
            "NTL_CONFIGURE_OPTIONS": 'CXXFLAGS="-O3 -march=native"',
        }
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_build("image", build)
        first, *rows = output.getvalue().splitlines()
        self.assertIn("against a candidate build (image image, Containerfile,", first)
        self.assertIn("FLINT_OWN_FLAGS='1'", first)
        configuration = {row.split()[1]: row for row in rows}
        self.assertIn("BLAS='OpenBLAS ", configuration["flint"])
        self.assertIn("CFLAGS='chosen by FLINT configure'", configuration["flint"])
        self.assertIn("CXXFLAGS='-O3 -march=native'", configuration["ntl"])

    def test_pinned_build_is_labelled_weaker_for_ntl_flint_and_gmp(self):
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_build("image")
        first = output.getvalue().splitlines()[0]
        self.assertIn("a weaker configuration for FLINT (", first)
        self.assertIn("NTL (its configure receives no CXXFLAGS argument)", first)
        self.assertIn("and GMP (the Debian package libgmp-dev=", first)

    def test_build_with_own_flags_and_native_gmp_is_not_weaker(self):
        build = window.default_build() | {
            "FLINT_OWN_FLAGS": "1", "GMP_SOURCE_VERSION": "6.3.0",
            "NTL_CONFIGURE_OPTIONS": 'CXXFLAGS="-O3 -march=native"',
        }
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_build("image", build)
        first, *rows = output.getvalue().splitlines()
        self.assertNotIn("weaker", first)
        gmp = next(row for row in rows if row.split()[1] == "gmp")
        # The GMP stage runs before the image sets CFLAGS, so its configure chooses them.
        self.assertIn("# gmp 6.3.0 CFLAGS='chosen by GMP configure' source configure=", gmp)
        self.assertIn("--enable-cxx", gmp)

    def test_resolve_build_merges_the_record_over_the_defaults(self):
        record = "FLINT_VERSION=3.6.0\nFLINT_OWN_FLAGS=1\n"
        with patch.object(window, "capture_container", return_value=(0, record, "")) as run:
            build = window.resolve_build("image", 30)
        self.assertEqual(build["FLINT_VERSION"], "3.6.0")
        self.assertEqual(build["FLINT_OWN_FLAGS"], "1")
        self.assertEqual(build["M4RIE_VERSION"], window.default_build()["M4RIE_VERSION"])
        self.assertTrue(run.call_args.kwargs["in_image"])

    def test_resolve_build_treats_only_an_absent_record_as_pinned(self):
        absent = (window.RECORD_ABSENT, "", "")
        with patch.object(window, "capture_container", return_value=absent):
            self.assertEqual(window.resolve_build("image", 30), window.default_build())
        for failure in ((125, "", "podman error"), (None, "", ""), (1, "", "")):
            with self.subTest(failure=failure), patch.object(window, "capture_container", return_value=failure):
                with self.assertRaises(ValueError):
                    window.resolve_build("image", 30)

    def test_filter_distinguishes_prime_and_binary_modulus(self):
        prime = window.field_key(7, FieldFamily.PRIME)
        binary = window.field_key(7, FieldFamily.BINARY)
        cases = [
            ("*:fgemm:7", Library.FFLAS, prime, True),
            ("*:fgemm:7", Library.M4RIE, binary, False),
            ("*:fgemm:0x7", Library.M4RIE, binary, True),
            ("*:fgemm:0x7", Library.FFLAS, prime, False),
            ("*:fgemm:GF(7)", Library.FFLAS, prime, True),
            ("*:fgemm:GF(7)", Library.M4RIE, binary, False),
            ("*:fgemm:02", Library.M4RI, window.field_key(2, FieldFamily.BINARY), True),
        ]
        for token, library, field, expected in cases:
            with self.subTest(token=token, library=library):
                selection = window.parse_selection(token)
                self.assertEqual(window.selection_matches(selection, library, Operation.FGEMM, field), expected)

    def test_cli_tokens_round_trip(self):
        libraries = "gf2 fflas flint linbox m4ri m4rie ntl *".split()
        operations = "pluq ref rref invert solve charpoly minpoly fgemm *".split()
        fields = [
            "*", "02", "0X11D",
            *(label for fields in window.DEFAULT_GRID.rectangles.values() for _, label, _ in fields.values()),
            *map(str, window.PRIME), *map(hex, window.BINARY),
        ]
        parser = window.argument_parser()
        token = ":".join(",".join(tokens) for tokens in (libraries, operations, fields))
        selection, = parser.parse_args(["--list", "--cell", token]).cell
        self.assertEqual(
            {item.value for item in selection},
            {f"{lib}:{op}:{field}" for lib in libraries for op in operations for field in fields},
        )
        for item in selection:
            self.assertIsInstance(item.library, (Library, window.Wildcard))
            self.assertIsInstance(item.op, (Operation, window.Wildcard))
            self.assertIsInstance(item.field, (window.FieldSelector, window.Wildcard))

        for flag in ("--list", "--check", "--check-fixtures", "--window", "--dense-list", "--dense-window", "--all-window"):
            with self.subTest(flag=flag):
                mode = parser.parse_args([flag]).mode
                self.assertIsInstance(mode, window.Mode)
                self.assertEqual(mode.value, flag)
        for token in ("ok", "timeout_pending", "singular", "qualification_failed", "unsupported", "failed"):
            self.assertEqual(Status(token).value, token)

    def test_queued_window_invocations_parse(self):
        parser = window.argument_parser()
        staged = ["--staged", "s"]
        for argv, mode in (
            ([*staged, "--budget", "30"], Mode.WINDOW),
            (["--window", *staged, "--budget", "30"], Mode.WINDOW),
            (["--dense", *staged, "--budget", "600", "--cell", "ntl:ref:0x100008299"], Mode.DENSE_WINDOW),
            (["--dense-window", *staged, "--budget", "600", "--cell", "fflas,linbox:invert:2147483647"],
             Mode.DENSE_WINDOW),
            (["--all", *staged], Mode.ALL_WINDOW),
            (["--all-window", *staged], Mode.ALL_WINDOW),
        ):
            with self.subTest(argv=argv):
                self.assertIs(parser.parse_args(window.window_arguments(argv)).mode, mode)

    def test_dense_list_emits_expired_driver_command_only_when_requested(self):
        descriptors = [f"{op.value},{field},4096" for field, ops in window.DENSE[Library.FLINT].items()
                       for op in ops]
        command = "flint_bench --dense-cell charpoly 7 4096 --seed 12648430"
        for flags in ([], ["--include-expired"]):
            with self.subTest(flags=flags), patch("sys.stdout", new_callable=StringIO) as output, \
                    patch.object(window, "resolve_image", return_value="image"), \
                    patch.object(window, "resolve_build", return_value=window.default_build()), \
                    patch.object(window, "bounded_read", return_value=descriptors), \
                    patch.object(sys, "argv", ["reference-window.py", "--dense-list", "--flint", "flint_bench",
                                               "--cell", "flint:charpoly:7", *flags]):
                self.assertEqual(window.main(), 0)
                self.assertIn("excluded:", output.getvalue().lower())
                lines = [line for line in output.getvalue().splitlines() if not line.startswith("#")]
                self.assertEqual(lines, [f"{command} # excluded"] if flags else [])

    def test_long_reference_expiry_is_listed_with_its_denominator(self):
        descriptors = [f"{op.value},{field},4096" for field, ops in window.DENSE[Library.FLINT].items()
                       for op in ops]
        command = "flint_bench --dense-cell charpoly 1000003 4096 --seed 12648430"
        for flags in ([], ["--include-expired"]):
            with self.subTest(flags=flags), patch("sys.stdout", new_callable=StringIO) as output, \
                    patch.object(window, "resolve_image", return_value="image"), \
                    patch.object(window, "resolve_build", return_value=window.default_build()), \
                    patch.object(window, "bounded_read", return_value=descriptors), \
                    patch.object(sys, "argv", ["reference-window.py", "--dense-list", "--flint", "flint_bench",
                                                "--cell", "flint:charpoly:1000003", *flags]):
                self.assertEqual(window.main(), 0)
                text = output.getvalue()
                self.assertIn("excluded:", text)
                self.assertIn("reached the 600 s outer budget on a Ryzen 9 5900X in the window of 2026-12-07; "
                              "see @/issue/100ac24f", text)
                self.assertIn("denominator=none", text)
                lines = [line for line in text.splitlines() if not line.startswith("#")]
                self.assertEqual(lines, [f"{command} # excluded"] if flags else [])

    def test_staged_dense_list_checks_only_the_staged_shared_primes(self):
        manifest = [f"{op},7,4096" for op in ("rref", "invert", "solve", "charpoly", "minpoly")]
        without_charpoly = [line for line in manifest if not line.startswith("charpoly")]
        with TemporaryDirectory() as directory:
            stage = Path(directory)
            (stage / "comparison-primes.inc").write_text(
                'comparison_primes!((7, "Fp_7", "GF(7)", 0x33, "shared"),'
                '(31, "Fp_31", "GF(31)", 0x44, "fflas"),)\n'
            )
            args = ["reference-window.py", "--dense-list", "--staged", directory,
                    "--flint", "flint_bench", "--cell", "flint:charpoly:7", "--include-expired"]
            for listing in (manifest, without_charpoly, [*manifest, "charpoly,31,4096", "future-op,7,4096", "rref,9,4096"]):
                with self.subTest(listing=listing), patch("sys.stdout", new_callable=StringIO) as output, \
                        patch.object(window, "resolve_image", return_value="image"), \
                        patch.object(window, "resolve_build", return_value=window.default_build()), \
                        patch.object(window, "bounded_read", return_value=listing) as read, \
                        patch.object(sys, "argv", args):
                    if listing is not without_charpoly:
                        self.assertEqual(window.main(), 0)
                        lines = [line for line in output.getvalue().splitlines() if not line.startswith("#")]
                        self.assertEqual(lines, ["flint_bench --dense-cell charpoly 7 4096 --seed 12648430 # excluded"])
                        read.assert_called_once_with(["flint_bench", "--dense-list"], 30, "image")
                    else:
                        with self.assertRaisesRegex(ValueError, "flint dense listing lacks cell charpoly:7"):
                            window.main()

    def test_dense_plan_runs_selected_cells_of_a_listing_with_extra_cells(self):
        listing = ["rref,7,4096", "invert,7,4096", "charpoly,7,4096", "charpoly,31,4096", "future-op,7,4096",
                   "invert,9,4096"]
        with patch.object(window, "bounded_read", return_value=listing):
            plan = window.plan_dense({lib: None for lib in window.DENSE} | {Library.FLINT: "flint_bench"}, 1, 30,
                                     "image", lambda lib, op, field: lib is Library.FLINT and field.id == 7
                                     and op in (window.Operation.INVERT, window.Operation.RREF))
        self.assertEqual(sorted((cell.op.value, cell.field.id) for cell in plan), [("invert", 7), ("rref", 7)])
        self.assertTrue(all(cell.command[:2] == ("flint_bench", "--dense-cell") for cell in plan))

    def test_selector_matching_no_grid_cell_is_an_error(self):
        with patch("sys.stderr", new_callable=StringIO) as output, \
                patch.object(sys, "argv", ["reference-window.py", "--dense-list", "--flint", "flint_bench",
                                           "--cell", "flint:invert:4099"]):
            with self.assertRaises(SystemExit) as error:
                window.main()
        self.assertEqual(error.exception.code, 2)
        self.assertIn("no requested cell matches", output.getvalue())

    def test_other_modes_reject_the_expired_listing_option(self):
        for mode in ("--list", "--check", "--window", "--dense-window", "--all-window", "--prime-eligibility"):
            with self.subTest(mode=mode), patch("sys.stderr", new_callable=StringIO) as output, \
                    patch.object(sys, "argv", ["reference-window.py", mode, "--include-expired"]):
                with self.assertRaises(SystemExit) as error:
                    window.main()
                self.assertEqual(error.exception.code, 2)
                self.assertIn("--include-expired requires --dense-list", output.getvalue())

    def test_unknown_tokens_are_rejected(self):
        parser = window.argument_parser()
        for token in ("unknown:invert:7", "fflas:unknown:7"):
            with self.subTest(token=token), patch("sys.stderr", new_callable=StringIO) as output:
                with self.assertRaises(SystemExit) as error:
                    parser.parse_args(["--list", "--cell", token])
                self.assertEqual(error.exception.code, 2)
                self.assertTrue(output.getvalue().endswith(f": error: no requested cell matches {token}\n"))
        with self.assertRaises(ValueError):
            Status("unknown")

    def test_selected_dense_operations_share_a_probe(self):
        selection = window.parse_selection("gf2,fflas,flint:invert,solve:7")
        manifests = {
            lib.value: [f"{op.value},{field},4096" for field, operations in window.DENSE[lib].items()
                        for op in operations]
            for lib in window.DENSE
        }

        def list_cells(command, budget, image):
            self.assertEqual(command[1:], ["--dense-list"])
            return manifests[command[0]]

        references = dict.fromkeys(window.DENSE, None) | {Library.FFLAS: "fflas", Library.FLINT: "flint"}
        with patch.object(window, "bounded_read", side_effect=list_cells) as read:
            plan = window.plan_dense(
                references, 80, 30, "image", lambda *key: window.selection_matches(selection, *key),
                gf2="fieldmatrix_dense",
            )
        self.assertEqual(len(plan), 6)
        self.assertEqual({cell.library for cell in plan}, {Library.GF2, Library.FFLAS, Library.FLINT})
        self.assertEqual({cell.op for cell in plan}, {Operation.INVERT, Operation.SOLVE})
        self.assertEqual(read.call_count, 2)

        with patch.object(window, "bounded_read", return_value=["81"]) as read:
            resolved = window.advance_dense_seeds(plan, "dense_seed", 600, "image")
        read.assert_called_once_with(["dense_seed", "7", "4096", "80"], 600, "image")
        self.assertEqual({cell.seed for cell in resolved}, {81})
        self.assertEqual({cell.command[-1] for cell in resolved}, {"81"})

    def test_recursion_respects_packed_word_alignment(self):
        applies = window.rect_config_applies
        self.assertFalse(applies(Library.M4RIE, Route("strassen-17"), 0x7, 32))
        self.assertTrue(applies(Library.M4RIE, Route("strassen-17"), 0x13, 32))
        self.assertFalse(applies(Library.M4RIE, Route("strassen-9"), 0x13, 32))
        self.assertTrue(applies(Library.M4RIE, Route("strassen-9"), 0x11D, 32))
        self.assertFalse(applies(Library.M4RIE, Route("strassen-5"), 0x11D, 8))
        self.assertTrue(applies(Library.M4RIE, Route("strassen-5"), 0x1002D, 8))
        self.assertFalse(applies(Library.FFLAS, Route("f32-winograd-4"), 251, 8))
        self.assertTrue(applies(Library.FFLAS, Route("f32-winograd-4"), 251, 32))

    def test_binary_square_plan_pairs_seeds_and_filters_advertised_routes(self):
        orders = (64, 256, 1024)
        routes = ("auto", "newton-john-single", "strassen-17", "add-strassen-17",
                  "strassen-9", "add-strassen-5", "sliced-blm-djb")
        selected = window.parse_selection("gf2,m4rie:fgemm:0x13")
        refs = {Library.M4RIE: "m4rie_bench"}

        def read(command, *_):
            if command == ["m4rie_bench", "--rect-config-list"]:
                return routes
            if command == ["rust", "--rect-binary-list", "square"]:
                return [f"19,{n},{n},{n},{n + 1},{n + 2}" for n in orders]
            binary = command == ["rust", "--rect-binary-list"]
            self.assertTrue(binary or command == ["rust", "--rect-list"], command)
            fields = window.BINARY if binary else window.PRIME
            return [f"{p},1024,1024,{n},1,2" for p in fields for n in (32, 8)]

        with patch.object(window, "bounded_read", side_effect=read):
            plan, _ = window.plan_rectangles(
                "rust", refs, 30, "image", lambda *key: window.selection_matches(selected, *key)
            )

        for n in orders:
            shape = (n,) * 3
            square = [cell for cell in plan if cell.shape == shape]
            rust, *native = square
            self.assertEqual(rust.benchmark_id, f"gemm_rect/Gf2m4_0x13/Gf2m4_0x13/{n}x{n}x{n}")
            self.assertEqual((rust.seed, rust.seed_b), (n + 1, n + 2))
            self.assertEqual([cell.config.value for cell in native],
                             [route for route in routes if route not in ("strassen-9", "add-strassen-5")])
            for cell in native:
                self.assertEqual(cell.fixture_key, rust.fixture_key)
                self.assertEqual(cell.command, (
                    "m4rie_bench", "--rect-binary", "19", str(n), str(n), str(n),
                    str(n + 1), str(n + 2), "--rect-config", cell.config.value,
                    "--warmup", "1", "--iters", "1",
                ))
                self.assertEqual(window.DENOMINATORS[window.denominator_key(cell)], window.PINNED_BUILD)

    def test_gf2_dense_plan_covers_the_reference_union(self):
        selection = window.parse_selection("gf2:*:*")
        refs = dict.fromkeys(window.DENSE, None)
        plan = window.plan_dense(
            refs, 80, 30, "image", lambda *key: window.selection_matches(selection, *key),
            gf2="fieldmatrix_dense",
        )
        self.assertEqual(
            {(cell.field.id, cell.op) for cell in plan},
            {(field, op) for fields in window.DENSE.values()
             for field, ops in fields.items() for op in ops},
        )
        self.assertEqual(len(plan), len({(cell.field, cell.op) for cell in plan}))
        for cell in plan:
            self.assertIs(cell.library, Library.GF2)
            self.assertEqual(cell.shape, (4096, 4096, 4096))
            self.assertEqual(cell.command, ("fieldmatrix_dense", "--dense-cell", cell.op.value,
                                            window.dense_argument(cell.field), "4096", "--seed", "80"))

    def test_gf2_pluq_plans_and_serializes_supported_ple_cells(self):
        selection = window.parse_selection("gf2:pluq:*")
        plan = window.plan_dense(
            dict.fromkeys(window.DENSE, None), 80, 600, "image",
            lambda *key: window.selection_matches(selection, *key), gf2="fieldmatrix_dense",
        )
        self.assertEqual(len(plan), len(window.PRIME) + 4)
        self.assertEqual(
            {cell.field.id for cell in plan},
            set(window.PRIME) | {2, 0x13, 0x11D, 0x1002D},
        )
        for cell in plan:
            self.assertIsNone(window.exclusion(cell))
            self.assertIs(cell.op, Operation.PLUQ)
            self.assertIs(cell.note, DenseNote.PLE_WITHOUT_COLUMN_PERMUTATION)
            self.assertEqual(cell.command[2], "pluq")
            self.assertEqual(cell.shape, (4096, 4096, 4096))
            sample = (f"gf2,pluq,{cell.field.label},4096,4096,4096,uniform,80,123,1")
            self.assertEqual(window.csv_sample(sample, cell), (123, 80))

        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_plan([], plan, 600, "image")
        self.assertEqual(output.getvalue().count(DenseNote.PLE_WITHOUT_COLUMN_PERMUTATION.value), len(plan))
        with (patch("sys.stdout", new_callable=StringIO) as output,
              patch.object(window, "executable_digest", return_value="digest")):
            writer = window.result_writer("image")
            window.write_result(writer, plan[0], 600, "image", Status.OK, [123])
        row, = csv.DictReader(line for line in output.getvalue().splitlines() if not line.startswith("#"))
        self.assertEqual(row["reason"], DenseNote.PLE_WITHOUT_COLUMN_PERMUTATION.value)

    def test_dense_fgemm_pairs_flint_and_gf2_at_the_mersenne_prime_only(self):
        mersenne = window.dense_field(Library.FLINT, 2**31 - 1)
        for library, fields in window.DENSE.items():
            for field_id, operations in fields.items():
                with self.subTest(library=library, field=field_id):
                    self.assertEqual(Operation.FGEMM in operations,
                                     library is Library.FLINT and field_id == mersenne.id)
        self.assertEqual({field for field, ops in window.DEFAULT_GRID.gf2_dense.items()
                          if Operation.FGEMM in ops}, {mersenne})

        selection = window.parse_selection("*:fgemm:*")
        manifest = [f"{op.value},{field},4096" for field, operations in window.DENSE[Library.FLINT].items()
                    for op in operations]
        references = dict.fromkeys(window.DENSE, None) | {Library.FLINT: "flint_bench"}
        with patch.object(window, "bounded_read", return_value=manifest):
            plan = window.plan_dense(references, 80, 30, "image",
                                     lambda *key: window.selection_matches(selection, *key),
                                     gf2="fieldmatrix_dense")
        self.assertEqual([(cell.library, cell.field, cell.command) for cell in plan], [
            (Library.GF2, mersenne,
             ("fieldmatrix_dense", "--dense-cell", "fgemm", "2147483647", "4096", "--seed", "80")),
            (Library.FLINT, mersenne,
             ("flint_bench", "--dense-cell", "fgemm", "2147483647", "4096", "--seed", "80")),
        ])
        for cell in plan:
            self.assertFalse(cell.rectangle)
            self.assertIsNone(window.exclusion(cell))
            sample = f"{cell.library.value},fgemm,GF(2^31-1),4096,4096,4096,uniform,80,123,1"
            self.assertEqual(window.csv_sample(sample, cell), (123, 80))
            with self.assertRaisesRegex(ValueError, "unexpected timing row"):
                window.csv_sample(sample.replace(",uniform,", ",uniform_rect_owned,"), cell)
        self.assertEqual(window.advance_dense_seeds(plan, "dense_seed", 600, "image"), plan)
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_plan([], plan, 600, "image")
        self.assertEqual([line for line in output.getvalue().splitlines() if not line.startswith("#")],
                         [" ".join(cell.command) for cell in plan])

        without_fgemm = [line for line in manifest if not line.startswith("fgemm,")]
        with patch.object(window, "bounded_read", return_value=without_fgemm):
            with self.assertRaisesRegex(ValueError, "flint dense listing lacks cell fgemm:2147483647"):
                window.plan_dense(references, 80, 30, "image", lambda lib, *_: lib is Library.FLINT)
        with patch.object(window, "bounded_read", return_value=[*manifest, "fgemm,7,4096"]):
            extra = window.plan_dense(references, 80, 30, "image", lambda lib, *_: lib is Library.FLINT)
        self.assertNotIn(("fgemm", "7"), {(cell.op.value, cell.command[3]) for cell in extra})

    def test_gf2_dense_fgemm_qualifies_both_operands_and_product_against_flint(self):
        selection = window.parse_selection("gf2:fgemm:2147483647")
        refs = dict.fromkeys(window.DENSE, None) | {Library.FLINT: "flint"}
        cell, = window.plan_dense(
            refs, 80, 30, "image", lambda *key: window.selection_matches(selection, *key),
            gf2="fieldmatrix_dense",
        )
        self.assertIs(window.dense_oracle(cell), Library.FLINT)
        n = window.DENSE_QUALIFICATION_ORDER
        expected = [" ".join(["1"] * (n * n))] * 3
        for index in (None, 0, 1, 2):
            actual = expected.copy()
            if index is not None:
                actual[index] = actual[index].replace("1", "0", 1)
            with (patch.object(window, "bounded_read", side_effect=[expected, actual]) as read,
                  patch("sys.stderr", new_callable=StringIO)):
                self.assertEqual(window.qualify_dense(cell, refs, "dense_seed", 30, "image"), index is None)
            args = ["--dense-smoke", "fgemm", "2147483647", str(n), "--seed", "80"]
            self.assertEqual([call.args for call in read.call_args_list], [
                (["flint", *args], 30, "image"),
                (["fieldmatrix_dense", *args], 30),
            ])

    def test_dense_pair_keeps_gf2_time_when_a_reference_times_out(self):
        refs = dict.fromkeys(window.DENSE, None) | {Library.FFLAS: "fflas", Library.FLINT: "flint"}
        selection = window.parse_selection("gf2,fflas,flint:invert:7")
        with patch.object(window, "bounded_read", side_effect=lambda command, *_: [
            f"{op.value},{field},4096"
            for field, ops in window.DENSE[Library(command[0])].items() for op in ops
        ]):
            plan = window.plan_dense(
                refs, 80, 30, "image", lambda *key: window.selection_matches(selection, *key),
                gf2="fieldmatrix_dense",
            )

        for flint_status, expected_ratio in ((Status.OK, 2.0), (Status.TIMEOUT_PENDING, None)):
            results = {
                Library.GF2: (Status.OK, 20),
                Library.FFLAS: (Status.OK, 10),
                Library.FLINT: (flint_status, 15 if flint_status is Status.OK else None),
            }
            with (patch.object(window, "time_cell", side_effect=lambda cell, *_: results[cell.library]),
                  patch.object(window, "write_result") as write):
                window.execute_dense(plan, 30, "image", None, Counter(), set())
            gf2 = next(call.args for call in write.call_args_list if call.args[1].library is Library.GF2)
            self.assertEqual((gf2[4], gf2[5], gf2[-1]), (Status.OK, [20], expected_ratio))

    def test_packed_ple_is_paired_with_m4ri_pluq(self):
        selection = window.parse_selection("gf2,m4ri:pluq:2")
        refs = dict.fromkeys(window.DENSE, None) | {Library.M4RI: "m4ri"}
        with patch.object(window, "bounded_read", return_value=[
            f"{op.value},2,4096" for op in window.DENSE[Library.M4RI][2]
        ]):
            gf2, m4ri = window.plan_dense(
                refs, 80, 30, "image",
                lambda *key: window.selection_matches(selection, *key), gf2="fieldmatrix_dense",
            )
        self.assertIs(window.dense_oracle(gf2), Library.M4RI)
        times = {gf2: (Status.OK, 20), m4ri: (Status.OK, 10)}
        with (patch.object(window, "time_cell", side_effect=lambda cell, *_: times[cell]),
              patch.object(window, "write_result") as write):
            window.execute_dense([gf2, m4ri], 30, "image", None, Counter(), set())
        result = next(call.args for call in write.call_args_list if call.args[1] == gf2)
        self.assertEqual((result[4], result[5], result[-1]), (Status.OK, [20], 2.0))

    def test_expired_dense_reference_cell_records_exclusion_and_times_gf2(self):
        field = window.dense_field(Library.FLINT, 7)
        shape = (window.DENSE_ORDER,) * 3
        reference = window.Cell(Library.FLINT, Operation.CHARPOLY, field, shape, 80, (), window.NATIVE_ROUTE)
        gf2 = window.Cell(Library.GF2, Operation.CHARPOLY, field, shape, 80, (), window.OWNED_ROUTE)
        counts = Counter()
        with (patch("sys.stdout", new_callable=StringIO) as output,
              patch.object(window, "time_cell", return_value=(Status.OK, 1)) as time):
            window.execute_dense([reference, gf2], 600, "image", window.result_writer("image"), counts, set())
        time.assert_called_once_with(gf2, 600, "image")
        rows = {row["lib"]: row for row in csv.DictReader(
            line for line in output.getvalue().splitlines() if not line.startswith("#"))}
        self.assertEqual(rows["gf2"]["wall_ns"], "1")
        row = rows["flint"]
        self.assertEqual(row["status"], "excluded")
        self.assertIn("30 s outer budget on a Ryzen 9 5900X", row["reason"])
        self.assertIn("O(n^3)", row["reason"])
        self.assertIn("nmod_mat_charpoly_danilevsky", row["reason"])
        self.assertEqual(row["n"], "4096")
        self.assertEqual(row["wall_ns"], "")
        with patch("sys.stdout", new_callable=StringIO) as output:
            window.print_plan([], [reference], 600, "image")
            self.assertIn(row["reason"], output.getvalue())

    def test_references_timed_at_the_600_s_budget_leave_the_expiry_exclusions(self):
        # Rows r2 and r3 of @/issue/89934c1b timed these cells within 600 s on 2026-12-04.
        timed = [(Library.NTL, Operation.CHARPOLY, field) for field in (7, 251, 65521, 2147483647)]
        timed += [(Library.FLINT, Operation.MINPOLY, field) for field in (7, 65521, 2147483647)]
        expired = [(Library.FLINT, Operation.CHARPOLY, field) for field in (7, 65521, 2147483647)]
        expired.append((Library.FLINT, Operation.MINPOLY, 251))
        shape = (window.DENSE_ORDER,) * 3
        for library, op, field_id in timed + expired:
            cell = window.Cell(library, op, window.dense_field(library, field_id), shape, 80, (),
                               window.NATIVE_ROUTE)
            with self.subTest(library=library, op=op, field=field_id):
                self.assertEqual(window.exclusion(cell) is None, (library, op, field_id) in timed)

    def test_gf2_dense_qualification_checks_input_and_output_and_blocks_timing(self):
        selection = window.parse_selection("gf2:solve:7")
        refs = dict.fromkeys(window.DENSE, None) | {Library.FFLAS: "fflas"}
        cell, = window.plan_dense(
            refs, 80, 30, "image", lambda *key: window.selection_matches(selection, *key),
            gf2="fieldmatrix_dense",
        )
        n = window.DENSE_QUALIFICATION_ORDER
        expected = [" ".join(["1"] * length) for length in (n * n, n, n)]
        for index in (None, 0, 1, 2):
            actual = expected.copy()
            if index is not None:
                actual[index] = actual[index].replace("1", "0", 1)
            with (patch.object(window, "bounded_read", side_effect=[["81"], expected, actual]) as read,
                  patch("sys.stderr", new_callable=StringIO)):
                passed = window.qualify_dense(cell, refs, "dense_seed", 30, "image")
            self.assertEqual(passed, index is None)
            args = ["--dense-smoke", "solve", "7", str(n), "--seed", "81"]
            self.assertEqual([call.args for call in read.call_args_list], [
                (["dense_seed", "7", str(n), "80"], 30, "image"),
                (["fflas", *args], 30, "image"),
                (["fieldmatrix_dense", *args], 30),
            ])
        counts = Counter()
        with patch.object(window, "time_cell") as time, patch.object(window, "write_result"):
            window.execute_dense([cell], 30, "image", None, counts, {cell})
        time.assert_not_called()
        self.assertEqual(counts, {Status.QUALIFICATION_FAILED: 1})

    def test_gf2_pluq_qualification_checks_seeded_input_and_reference_rank(self):
        selection = window.parse_selection("gf2:pluq:7")
        refs = dict.fromkeys(window.DENSE, None) | {Library.FFLAS: "fflas"}
        cell, = window.plan_dense(
            refs, 80, 30, "image", lambda *key: window.selection_matches(selection, *key),
            gf2="fieldmatrix_dense",
        )
        n = window.DENSE_QUALIFICATION_ORDER
        matrix = ["1"] * (n * n)
        reduced = ["1"] * n + ["0"] * (n * n - n)
        expected = [" ".join(matrix), " ".join(reduced)]
        for rank, passed in (("1", True), ("2", False)):
            actual = [" ".join(matrix), rank]
            with (patch.object(window, "bounded_read", side_effect=[expected, actual]) as read,
                  patch("sys.stderr", new_callable=StringIO)):
                self.assertEqual(window.qualify_dense(cell, refs, "dense_seed", 30, "image"), passed)
            self.assertEqual([call.args for call in read.call_args_list], [
                (["fflas", "--dense-smoke", "rref", "7", str(n), "--seed", "80"], 30, "image"),
                (["fieldmatrix_dense", "--dense-smoke", "pluq", "7", str(n), "--seed", "80"], 30),
            ])

    def test_dense_gf2_times_out_with_the_host_runner(self):
        selection = window.parse_selection("gf2:invert:0x11d")
        cell, = window.plan_dense(
            dict.fromkeys(window.DENSE, None), 80, 30, "image",
            lambda *key: window.selection_matches(selection, *key), gf2="fieldmatrix_dense",
        )
        with patch.object(window, "capture", return_value=(None, "", "")) as capture:
            self.assertEqual(window.time_cell(cell, 30, "image"), (Status.TIMEOUT_PENDING, None))
        command, _, env = capture.call_args.args
        self.assertEqual(command, cell.command)
        self.assertEqual(env["RAYON_NUM_THREADS"], "1")

    def test_fastest_requires_a_complete_width_sweep(self):
        rows = [(Status.OK, [13, 11, 12]), (Status.OK, [9, 9, 12]), (Status.QUALIFICATION_FAILED, [])]
        self.assertEqual(window.fastest([0, 1], rows), 1)
        self.assertIsNone(window.fastest([0, 1, 2], rows))


def full_rank(field, order, seed, binary):
    draws = window.check["splitmix"](seed)
    cardinality = 1 << (field.bit_length() - 1) if binary else field
    rows = [[next(draws) % cardinality for _ in range(order)] for _ in range(order)]
    for col in range(order):
        row = next((row for row in range(col, order) if rows[row][col]), None)
        if row is None:
            return False
        rows[col], rows[row] = rows[row], rows[col]
        pivot = rows[col]
        for other in rows[col + 1:]:
            # Cross-multiply instead of normalizing the pivot.
            if binary:
                multiply = window.check["binary_product"]
                other[col:] = [multiply(pivot[col], y, field) ^ multiply(other[col], x, field)
                               for x, y in zip(pivot[col:], other[col:], strict=True)]
            else:
                other[col:] = [(pivot[col] * y - other[col] * x) % field
                               for x, y in zip(pivot[col:], other[col:], strict=True)]
    return True


class DenseDriverBuild(unittest.TestCase):
    """A dense gf2 driver is staged and timed only with the record of an accepted build."""

    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.driver = self.root / "fieldmatrix_dense"
        self.driver.write_text("#!/bin/sh\nexit 1\n")
        self.driver.chmod(0o755)

    def record(self, core=("bench-seed",), kernels=()):
        window.timed_build.record_path(self.driver).write_text(json.dumps(dict(
            sha256=window.timed_build.digest(self.driver), gf2_core_features=[list(core)],
            gf2_kernels_simd_features=[list(kernels)], gf2_coding_features=[])))

    def refused_records(self):
        yield "missing", lambda: window.timed_build.record_path(self.driver).unlink(missing_ok=True)
        yield "gf2-core was built with test-support", lambda: self.record(core=("test-support",))
        yield "gf2-kernels-simd was built with test-support", lambda: self.record(kernels=("test-support",))

    def main(self, mode, cell="gf2:rref:7"):
        with patch("sys.stdout", new_callable=StringIO), patch("sys.stderr", new_callable=StringIO) as errors, \
                patch.object(window, "resolve_image", return_value="image"), \
                patch.object(window, "resolve_build", return_value=window.default_build()), \
                patch.object(window, "bounded_read", return_value=["rref,7,4096"]), \
                patch.object(window, "qualify_dense", return_value=True), \
                patch.object(window, "execute_dense") as execute, \
                patch.object(sys, "argv", ["reference-window.py", mode, "--gf2-dense", str(self.driver),
                                           "--flint", "flint_bench", "--cell", cell]):
            try:
                status = window.main()
            except SystemExit as error:
                status = error.code
        return status, execute.called, errors.getvalue()

    def test_a_dense_window_refuses_a_driver_with_test_support_or_no_record(self):
        for message, prepare in self.refused_records():
            with self.subTest(message):
                prepare()
                status, executed, errors = self.main("--dense-window")
                self.assertEqual((status, executed), (2, False))
                self.assertIn(message, errors)

    def test_a_dense_window_times_an_accepted_driver_and_states_its_features(self):
        self.record()
        status, executed, errors = self.main("--dense-window")
        self.assertEqual((status, executed), (0, True), errors)
        self.assertIn("built without test-support: gf2-core [bench-seed]", errors)

    def test_a_window_without_gf2_cells_and_a_listing_need_no_record(self):
        self.assertEqual(self.main("--dense-list")[0], 0)
        self.assertEqual(self.main("--dense-window", "flint:rref:7")[:2], (0, True))

    def test_staging_refuses_a_driver_with_test_support_or_no_record(self):
        for message, prepare in self.refused_records():
            with self.subTest(message):
                prepare()
                stage = self.root / "stage"
                run = subprocess.run(
                    ["bash", str(Path(__file__).with_name("stage-reference-window.sh")), str(stage),
                     str(self.driver), str(self.driver)],
                    env={**os.environ, "GF2_BENCH_TAG": "gf2-bench:absent"}, capture_output=True, text=True)
                self.assertNotEqual(run.returncode, 0)
                self.assertIn(message, run.stderr)
                self.assertFalse(stage.exists())


@unittest.skipUnless(os.environ.get("GF2_REFERENCE_GEMM"), "provide the built fieldmatrix_gemm executable")
class RustProductComparison(unittest.TestCase):
    def test_legacy_descriptors_and_measured_smoke_outputs(self):
        import hashlib
        check = window.check
        rust = os.environ["GF2_REFERENCE_GEMM"]
        historical = (7, 31, 251, 65521, 2147483647)
        cells = check["grid"](rust, FieldFamily.PRIME)
        for flag, digest in (
            ("--rect-list", "d868716e0d1573337a948f26c9126ba0818bcc391d7047a3aadd7a8668c5ce22"),
            ("--rect-smoke", "5c862ded01c894f5b6705e9ae1e3c6f6fc079ec87b8db98c60b9a44a2ffb927e"),
        ):
            lines = [line for line in check["run"](rust, flag)
                     if int(line.partition(",")[0]) in historical]
            self.assertEqual(hashlib.sha256(("\n".join(lines) + "\n").encode()).hexdigest(), digest)
        for _, (case, actual) in check["fixtures"](rust, FieldFamily.PRIME, cells):
            self.assertEqual(actual, check["seeded_fixture"](case, False))

    def test_binary_square_listing_and_reduced_fixtures(self):
        import hashlib
        check = window.check
        rust = os.environ["GF2_REFERENCE_GEMM"]
        for flag, digest in (
            ("--rect-binary-list", "761a5ae0aa22f7742c623b369580dd3c6c2b4c56a1d5625f828f57dc2330c920"),
            ("--rect-binary-smoke", "4c0e69a7922349d2acb00ddb07d4eed21e55f064540e3e24cd30d3392747e2e3"),
        ):
            lines = check["run"](rust, flag, "square")
            self.assertEqual(hashlib.sha256(("\n".join(lines) + "\n").encode()).hexdigest(), digest)
        grids = window.rectangle_grids(rust, 30, window.DEFAULT_GRID)
        self.assertEqual(window.qualify(rust, [], grids, 30, None), set())


@unittest.skipUnless(os.environ.get("GF2_REFERENCE_COLLISION_STAGE"), "requires a stage built with GF(19)")
class NativeFamilyCollision(unittest.TestCase):
    def test_planner_qualifies_colliding_fields_and_binary32(self):
        self.assertIn(19, window.PRIME, "run in the comparison checkout configured with GF(19)")
        stage = Path(os.environ["GF2_REFERENCE_COLLISION_STAGE"])
        refs = {lib: str(stage / f"{lib.value}_bench") for lib in window.DENSE}
        image = (stage / "image-id.txt").read_text().strip()
        choice = window.parse_selection("gf2,fflas,m4rie,ntl:pluq,invert:19,0x13,0x100008299")
        plan = window.plan_dense(refs, 80, 60, image,
                                 lambda *key: window.selection_matches(choice, *key),
                                 gf2=str(stage / "fieldmatrix_dense"))
        observed = {}
        for cell in plan:
            if cell.library is Library.GF2:
                passed = window.qualify_dense(cell, refs, str(stage / "dense_seed"), 60, image)
                observed[(cell.field.family, cell.field.id, cell.op)] = (window.dense_oracle(cell), passed)
        expected = {
            (family, field_id, operation): (library, True)
            for family, field_id, library, operations in (
                (FieldFamily.PRIME, 19, Library.FFLAS, (Operation.PLUQ, Operation.INVERT)),
                (FieldFamily.BINARY, 0x13, Library.M4RIE, (Operation.PLUQ, Operation.INVERT)),
                (FieldFamily.BINARY, 0x100008299, Library.NTL, (Operation.INVERT,)),
            )
            for operation in operations
        }
        self.assertEqual(observed, expected)


@unittest.skipUnless(os.environ.get("GF2_DENSE_SEED_PROBE"), "provide the staged dense_seed executable")
class NativeSeed(unittest.TestCase):
    def test_probe_matches_independent_elimination(self):
        probe = os.environ["GF2_DENSE_SEED_PROBE"]
        image = window.resolve_image(os.environ.get("GF2_REFERENCE_IMAGE"), 30)
        cases = [(window.field_key(2, FieldFamily.BINARY), n) for n in (1, 63, 64, 65)]
        cases.extend((field, 5) for field in window.DEFAULT_GRID.gf2_dense if field.id != 2)
        for field, order in cases:
            with self.subTest(field=field.label, order=order):
                seed = 0
                while not full_rank(field.id, order, seed, field.family is FieldFamily.BINARY):
                    seed += 1
                command = [probe, window.dense_argument(field), str(order), "0"]
                self.assertEqual(window.bounded_read(command, 30, image), [str(seed)])
        status, _ = window.checked_run([probe, "2", "0", "0"], 30, image=image)
        self.assertIs(status, Status.FAILED)


if __name__ == "__main__":
    unittest.main()
