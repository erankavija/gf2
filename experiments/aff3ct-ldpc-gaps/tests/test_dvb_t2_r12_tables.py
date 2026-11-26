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


class LegacyProjectionTests(unittest.TestCase):
    def test_legacy_projection_matches_runtime_annotation(self):
        repo = subprocess.run(
            ["git", "-C", str(SCRIPT.parent), "rev-parse", "--show-toplevel"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
        annotator = pathlib.Path(repo) / "target/release/dvb_t2_aff3ct_point"
        self.assertTrue(
            annotator.is_file(),
            "build the annotator with: cargo build --release -p aff3ct-ldpc-gaps "
            "--bin dvb_t2_aff3ct_point",
        )

        legacy_rows = [
            "|| 1.2 | 100 | 32400 | 5 | 5.00% ||",
            "|| 1.5 | 10 | 32400 | 0 | 0.00% ||",
        ]
        with tempfile.TemporaryDirectory() as temp:
            log = pathlib.Path(temp) / "legacy.log"
            log.write_text(
                "COMMAND /usr/bin/aff3ct --sim-seed 7\n"
                f"{legacy_rows[0]}\n"
                "COMMAND /usr/bin/aff3ct --sim-seed 8\n"
                f"{legacy_rows[1]}\n"
            )
            projected = io.StringIO()
            with contextlib.redirect_stdout(projected):
                tables.project(log, annotator)

        table_rows = projected.getvalue().splitlines()
        for line_number, legacy_row in zip((2, 4), legacy_rows):
            runtime = subprocess.run(
                [str(annotator)],
                input=f"{legacy_row}\n",
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
            low, high = (
                float(value)
                for value in tables.fields(runtime)["fer_wilson95"].strip("[]").split(",")
            )
            table_row = next(
                line
                for line in table_rows
                if line.startswith(f"| {line_number} | AFF3CT |")
            )
            projected_interval = [
                cell.strip() for cell in table_row.strip("|").split("|")
            ][7]
            self.assertEqual(projected_interval, f"[{low:.3e}, {high:.3e}]")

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
