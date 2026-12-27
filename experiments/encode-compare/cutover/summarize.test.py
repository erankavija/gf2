"""Behavioral checks for the cutover table using synthetic rounds."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SUMMARY = Path(__file__).with_name("summarize.py")
COUNTED = "encode_batch_into (D-7 counted cell)"
OWNING = "encode_batch (allocating, unlike comparison)"


def run_summary(*configs, started_ms="1798891234567"):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "rounds.tsv"
        with path.open("w") as rounds:
            for role, arm, config, samples in configs:
                for index, (seconds, digest, status) in enumerate(samples, 1):
                    print(
                        index, role, arm, config, "W1", "B1", 1, 5, 1000000,
                        seconds, digest, status,
                        started_ms if status == "timed" else "", sep="\t", file=rounds,
                    )
        return subprocess.run(
            [sys.executable, "-B", str(SUMMARY), str(path)],
            check=False, capture_output=True, text=True,
        )


def samples(*seconds, digest="123"):
    return [(value, digest, "timed") for value in seconds]


class SummaryTest(unittest.TestCase):
    def test_start_time_does_not_change_the_table(self):
        rows = [
            ("pre", "gf2 pre", COUNTED, samples(2, 4)),
            ("current", "gf2", COUNTED, samples(1, 2)),
            ("external", "bchlib", "fast", samples(2, 3)),
        ]
        first = run_summary(*rows)
        second = run_summary(*rows, started_ms="1798891234999")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(first.stdout, second.stdout)
        self.assertNotIn("1798891234567", first.stdout)

    def test_timed_rows_need_a_start_time(self):
        for stamp in ("", "unknown"):
            result = run_summary(("current", "gf2", COUNTED, samples(1)), started_ms=stamp)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("start_utc_ms", result.stderr)

    def test_each_current_configuration_compares_to_each_fastest_external(self):
        result = run_summary(
            ("current", "gf2", COUNTED, samples(1, 2)),
            ("current", "gf2", OWNING, samples(4, 5)),
            ("external", "bchlib", "slow", samples(8, 9)),
            ("external", "bchlib", "fast", samples(2, 3)),
            ("external", "AFF3CT", "inter", samples(5, 6)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [row for row in result.stdout.splitlines() if "| gf2 |" in row]
        self.assertEqual(len(rows), 2)
        self.assertIn(COUNTED, rows[0])
        self.assertIn("bchlib=1.80; AFF3CT=4.09", rows[0])
        self.assertIn("bchlib: within spread; AFF3CT: gf2 faster", rows[0])
        self.assertIn(OWNING, rows[1])
        self.assertIn("bchlib=0.54; AFF3CT=1.23", rows[1])
        self.assertIn("bchlib: gf2 slower (unlike comparison)", rows[1])
        self.assertIn("AFF3CT: within spread (unlike comparison)", rows[1])
        self.assertEqual(result.stdout.count("fast (fastest)"), 1)
        self.assertNotIn("| slow |", result.stdout)

    def test_only_allocating_external_verdict_is_an_unlike_comparison(self):
        result = run_summary(
            ("pre", "gf2 da47ec768", "BchEncoder::encode_batch", samples(3)),
            ("current", "gf2", f"BatchEncoder::{COUNTED} on LayoutView", samples(1)),
            ("current", "gf2", f"BatchEncoder::{OWNING} on LayoutView", samples(1)),
            ("external", "bchlib", "fast", samples(2)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        counted, allocating = [row for row in result.stdout.splitlines() if "| gf2 |" in row]
        self.assertNotIn("unlike comparison", counted)
        self.assertIn("| pre: gf2 faster; bchlib: gf2 faster (unlike comparison) |", allocating)

    def test_pre_cutover_arm_gets_a_ratio_and_a_row(self):
        result = run_summary(
            ("pre", "gf2 da47ec768", "BchEncoder::encode_batch", samples(4, 5)),
            ("current", "gf2", COUNTED, samples(1, 2)),
            ("external", "bchlib", "fast", samples(2, 3)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("| gf2 da47ec768 | BchEncoder::encode_batch |", result.stdout)
        self.assertIn("pre=3.33; bchlib=1.80", result.stdout)
        self.assertIn("pre: gf2 faster; bchlib: within spread", result.stdout)

    def test_skipped_pre_cutover_arm_renders_without_a_ratio(self):
        result = run_summary(
            ("pre", "gf2 da47ec768", "legacy", [(0, "0", "skipped:W1 only")]),
            ("current", "gf2", COUNTED, samples(1, 2)),
            ("external", "bchlib", "fast", samples(2, 3)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("| legacy | - | - | - | skipped:W1 only |", result.stdout)
        self.assertIn("| bchlib=1.80 |", result.stdout)
        self.assertNotIn("pre=", result.stdout)

    def test_pre_cutover_digest_mismatch_is_reported(self):
        result = run_summary(
            ("pre", "gf2 da47ec768", "legacy", samples(4, digest="999")),
            ("current", "gf2", COUNTED, samples(1)),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("legacy | - | - | - | output differs |", result.stdout)
        self.assertNotIn("pre=", result.stdout)

    def test_projection_leaves_the_timed_current_digest_available(self):
        result = run_summary(
            ("current", "gf2", OWNING, [(0, "0", "projected:11.0")]),
            ("current", "gf2", COUNTED, samples(1)),
            ("external", "bchlib", "incorrect", samples(1, digest="999")),
            ("external", "bchlib", "correct", samples(2)),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("incorrect | - | - | - | output differs |", result.stdout)
        self.assertIn("correct (fastest)", result.stdout)
        self.assertIn("bchlib=2.00", result.stdout)

    def test_rejected_counted_config_cannot_supply_a_ratio(self):
        result = run_summary(
            ("current", "gf2", COUNTED, samples(1) + samples(1, digest="999")),
            ("current", "gf2", OWNING, samples(4)),
            ("external", "bchlib", "correct", samples(2)),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f"{COUNTED} | - | - | - | output differs |", result.stdout)
        self.assertIn("| correct (fastest) | 2.5 | 2.5..2.5 | - | - |", result.stdout)
        self.assertIn("bchlib=0.50", result.stdout)
        self.assertNotIn("bchlib=2.00", result.stdout)

    def test_disagreeing_current_digests_cannot_supply_ratios(self):
        result = run_summary(
            ("current", "gf2", COUNTED, samples(1, digest="999")),
            ("current", "gf2", OWNING, samples(4)),
            ("external", "bchlib", "external", samples(2)),
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout.count("output differs"), 2)
        self.assertNotIn("bchlib=", result.stdout)

    def test_external_only_cell_reports_fastest_without_a_comparison(self):
        result = run_summary(
            ("external", "bchlib", "slow", samples(3)),
            ("external", "bchlib", "fast", samples(2)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("| fast (fastest) | 2.5 | 2.5..2.5 | - | - |", result.stdout)
        self.assertNotIn("| slow |", result.stdout)


if __name__ == "__main__":
    unittest.main()
