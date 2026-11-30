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
        prime = window.field_key(7, False)
        binary = window.field_key(7, True)
        self.assertTrue(window.selection_matches(window.parse_selection("*:fgemm:7"), "fflas", "fgemm", prime))
        self.assertFalse(window.selection_matches(window.parse_selection("*:fgemm:7"), "m4rie", "fgemm", binary))
        self.assertTrue(window.selection_matches(window.parse_selection("*:fgemm:0x7"), "m4rie", "fgemm", binary))
        self.assertFalse(window.selection_matches(window.parse_selection("*:fgemm:0x7"), "fflas", "fgemm", prime))

    def test_selected_dense_operations_share_a_probe(self):
        selection = window.parse_selection("fflas,flint:invert,solve:7")
        manifests = {
            lib: [f"{op},{field},4096" for field, operations in window.DENSE[lib].items() for op in operations]
            for lib in window.DENSE
        }

        def list_cells(command, budget, image):
            self.assertEqual(command[1:], ["--dense-list"])
            return manifests[command[0]]

        with patch.object(window, "bounded_read", side_effect=list_cells) as read:
            plan = window.plan_dense(dict.fromkeys(window.DENSE, None) | {"fflas": "fflas", "flint": "flint"},
                                     80, 30, "image", lambda *key: window.selection_matches(selection, *key))
        self.assertEqual(len(plan), 4)
        self.assertEqual(read.call_count, 2)

        with patch.object(window, "bounded_read", return_value=["81"]) as read:
            resolved = window.advance_dense_seeds(plan, "dense_seed", 600, "image")
        read.assert_called_once_with(["dense_seed", "7", "4096", "80"], 600, "image")
        self.assertEqual({cell.seed for cell in resolved}, {81})
        self.assertEqual({cell.command[-1] for cell in resolved}, {"81"})

    def test_recursion_respects_packed_word_alignment(self):
        applies = window.rect_config_applies
        self.assertFalse(applies("m4rie", "strassen-17", 0x7, 32))
        self.assertTrue(applies("m4rie", "strassen-17", 0x13, 32))
        self.assertFalse(applies("m4rie", "strassen-9", 0x13, 32))
        self.assertTrue(applies("m4rie", "strassen-9", 0x11D, 32))
        self.assertFalse(applies("m4rie", "strassen-5", 0x11D, 8))
        self.assertTrue(applies("m4rie", "strassen-5", 0x1002D, 8))
        self.assertFalse(applies("fflas", "f32-winograd-4", 251, 8))
        self.assertTrue(applies("fflas", "f32-winograd-4", 251, 32))

    def test_fastest_requires_a_complete_width_sweep(self):
        rows = [("ok", [13, 11, 12]), ("ok", [9, 9, 12]), ("qualification_failed", [])]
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
        self.assertEqual(status, "failed")


if __name__ == "__main__":
    unittest.main()
