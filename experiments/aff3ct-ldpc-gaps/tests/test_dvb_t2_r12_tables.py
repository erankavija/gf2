import contextlib
import importlib.util
import io
import pathlib
import subprocess
import tempfile
import unittest


SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "dvb-t2-r12-tables.py"
SPEC = importlib.util.spec_from_file_location("dvb_t2_r12_tables", SCRIPT)
tables = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(tables)


# A stand-in for the Rust annotator: the projection's contract with it is one
# output line per input line, result rows gaining `fer_wilson95=[low,high]`.
# The interval itself is the Rust binary's, tested beside it.
STUB_ANNOTATOR = """#!/usr/bin/env python3
import sys
for line in sys.stdin.read().splitlines():
    if line.lstrip().startswith("||"):
        cells = [c.strip() for c in line.replace("||", "|").split("|")]
        line = f"{line} fer_wilson95=[{int(cells[4]) / 1000:.3e},{int(cells[2]) / 1000:.3e}]"
    print(line)
"""


class LegacyProjectionTests(unittest.TestCase):
    def test_legacy_rows_take_the_annotator_interval_in_one_batch(self):
        legacy_rows = [
            "|| 1.2 | 100 | 32400 | 5 | 5.00% ||",
            "|| 1.5 | 10 | 32400 | 0 | 0.00% ||",
        ]
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            annotator = temp / "annotator"
            calls = temp / "calls"
            annotator.write_text(
                STUB_ANNOTATOR.replace(
                    "import sys\n",
                    f"import sys\nopen({str(calls)!r}, 'a').write('call\\n')\n",
                )
            )
            annotator.chmod(0o755)
            log = temp / "legacy.log"
            log.write_text(
                "COMMAND /usr/bin/aff3ct --sim-seed 7\n"
                f"{legacy_rows[0]}\n"
                "COMMAND /usr/bin/aff3ct --sim-seed 8\n"
                f"{legacy_rows[1]}\n"
            )
            projected = io.StringIO()
            with contextlib.redirect_stdout(projected):
                tables.project(log, annotator)
            self.assertEqual(calls.read_text().count("call"), 1)

        table_rows = projected.getvalue().splitlines()
        for line_number, expected in ((2, "[5.000e-03, 1.000e-01]"), (4, "[0.000e+00, 1.000e-02]")):
            table_row = next(
                line for line in table_rows if line.startswith(f"| {line_number} | AFF3CT |")
            )
            interval = [cell.strip() for cell in table_row.strip("|").split("|")][7]
            self.assertEqual(interval, expected)

    def test_missing_annotator_error_names_log_line_and_build_command(self):
        row = "|| 1.2 | 100 | 32400 | 5 | 5.00% ||"
        with tempfile.TemporaryDirectory() as temp:
            log = pathlib.Path(temp) / "legacy.log"
            with self.assertRaises(SystemExit) as raised:
                tables.annotate_legacy_rows(log, [(17, row)], pathlib.Path(temp) / "missing")

        message = str(raised.exception)
        self.assertIn(f"{log}:17", message)
        self.assertIn(
            "cargo build --release -p aff3ct-ldpc-gaps --bin dvb_t2_aff3ct_point",
            message,
        )


if __name__ == "__main__":
    unittest.main()
