"""Unit tests for the reference plan, plus optional pinned native seed witnesses."""

import importlib.util
from io import StringIO
import os
from pathlib import Path
import sys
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


class ReferencePlan(unittest.TestCase):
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
                    set(configuration), {"givaro", "fflas-ffpack", "flint", "linbox", "m4ri", "m4rie", "ntl"},
                )
                for row in configuration.values():
                    self.assertIn("-march=native", row)
                    self.assertIn("configure=", row)
                    self.assertIn("BLAS=", row)
                self.assertIn("BLAS='OpenBLAS ", configuration["fflas-ffpack"])
                self.assertIn("BLAS='none'", configuration["flint"])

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
            "*", "02", "0X11D", *window.FIELDS_BY_LABEL,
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

        for flag in ("--list", "--check", "--window", "--dense-list", "--dense-window", "--all-window"):
            with self.subTest(flag=flag):
                mode = parser.parse_args([flag]).mode
                self.assertIsInstance(mode, window.Mode)
                self.assertEqual(mode.value, flag)
        for token in ("ok", "timeout_pending", "singular", "qualification_failed", "failed"):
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
        selection = window.parse_selection("fflas,flint:invert,solve:7")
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
            )
        self.assertEqual(len(plan), 4)
        self.assertEqual({cell.library for cell in plan}, {Library.FFLAS, Library.FLINT})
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


@unittest.skipUnless(os.environ.get("GF2_DENSE_SEED_PROBE"), "provide the staged dense_seed executable")
class NativeSeed(unittest.TestCase):
    def test_probe_matches_independent_elimination(self):
        probe = os.environ["GF2_DENSE_SEED_PROBE"]
        image = window.resolve_image(os.environ.get("GF2_REFERENCE_IMAGE"), 30)
        for field, order in [(2, n) for n in (1, 63, 64, 65)] + [
            (7, 5), (251, 5), (2147483647, 5), (0x13, 5), (0x11D, 5),
            (0x1002D, 5), (0x100008299, 5),
        ]:
            with self.subTest(field=field, order=order):
                seed = 0
                while not full_rank(field, order, seed, field not in window.PRIME):
                    seed += 1
                self.assertEqual(window.bounded_read([probe, str(field), str(order), "0"], 30, image),
                                 [str(seed)])
        status, _ = window.checked_run([probe, "2", "0", "0"], 30, image=image)
        self.assertIs(status, Status.FAILED)


if __name__ == "__main__":
    unittest.main()
