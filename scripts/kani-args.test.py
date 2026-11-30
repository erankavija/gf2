#!/usr/bin/env python3
"""Check selection and validation without starting Kani."""

from pathlib import Path
import runpy
import unittest


kani_args = runpy.run_path(str(Path(__file__).with_name("kani-args.py")))["kani_args"]


class KaniArgsTest(unittest.TestCase):
    def test_runs(self):
        selection = {
            "local": ["light", "light::extra"],
            "hosted": {"blocking": ["cpu"], "nightly": ["heavy"]},
        }
        local = ["-p", "gf2-core", "--no-default-features",
                 "--harness", "light", "--harness", "light::extra"]
        self.assertEqual(kani_args(selection, "local"), local)
        self.assertEqual(kani_args(selection, "blocking"), local + ["--harness", "cpu"])
        self.assertEqual(kani_args(selection, "nightly"),
                         ["-p", "gf2-core", "--harness", "heavy"])

    def test_missing_or_invalid_set(self):
        hosted = {"blocking": ["cpu"], "nightly": ["heavy"]}
        cases = (
            ({"hosted": hosted}, "local"),
            ({"local": ["light"]}, r"\[hosted\]"),
            ({"local": ["light"], "hosted": {"nightly": ["heavy"]}}, "hosted.blocking"),
            ({"local": ["light"], "hosted": {"blocking": ["cpu"]}}, "hosted.nightly"),
            ({"local": [], "hosted": hosted}, "local"),
            ({"local": ["--help"], "hosted": hosted}, "local"),
        )
        for selection, invalid in cases:
            with self.subTest(selection=selection):
                with self.assertRaisesRegex(ValueError, invalid):
                    kani_args(selection, "local")


if __name__ == "__main__":
    unittest.main()
