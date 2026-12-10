"""Failed extraction must not verify stale committed artifacts."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).parents[1] / "verify-lean.sh"


class FreshExtractionTests(unittest.TestCase):
    def run_failed_extraction(self, charon_writes: bool) -> str:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            shutil.copyfile(SCRIPT, root / "scripts/verify-lean.sh")
            binaries = root / "tools/bin"
            binaries.mkdir(parents=True)
            charon = binaries / "charon"
            charon.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\nfrom pathlib import Path\n"
                + ("Path(sys.argv[sys.argv.index('--dest-file') + 1]).write_text('fresh')\n"
                   if charon_writes else "")
            )
            charon.chmod(0o755)
            shutil.copyfile(charon, binaries / "charon-driver")
            (binaries / "charon-driver").chmod(0o755)
            aeneas = binaries / "aeneas"
            aeneas.write_text("#!/bin/sh\nexit 1\n")
            aeneas.chmod(0o755)
            artifacts = root / "target/charon"
            artifacts.mkdir(parents=True)
            for crate in ("gf2_core", "gf2_algebra"):
                (artifacts / f"{crate}.llbc").write_text("stale")
            snapshots = {}
            for crate in ("Gf2Core", "Gf2Algebra"):
                generated = root / "proofs" / crate
                generated.mkdir(parents=True)
                for name in ("Types.lean", "Funs.lean", "FunsExternal_Template.lean",
                             "TypesExternal_Template.lean", "FunsExternal.lean"):
                    path = generated / name
                    path.write_text("stale")
                    snapshots[path] = path.read_bytes()
            env = dict(os.environ, LEAN_TOOLS_DIR=str(root / "tools"))
            env["PATH"] = f"{binaries}:{env['PATH']}"
            result = subprocess.run(
                ["bash", str(root / "scripts/verify-lean.sh")],
                env=env, text=True, capture_output=True, check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            for path, contents in snapshots.items():
                self.assertEqual(path.read_bytes(), contents)
            return result.stdout + result.stderr

    def stub_repository(self, root: Path):
        """Stub tools in a Git repository at root; return its verify and commit calls."""
        scripts = root / "scripts"
        scripts.mkdir()
        shutil.copyfile(SCRIPT, scripts / SCRIPT.name)
        for name in ("fix-aeneas-dupes.py", "fix-aeneas-gf2algebra.py"):
            (scripts / name).write_text("")
        lake = scripts / "lake-build-strict.sh"
        lake.write_text("#!/bin/sh\necho 'Lake ran'\n")
        lake.chmod(0o755)
        tools = root / "tools/bin"
        tools.mkdir(parents=True)
        charon = tools / "charon"
        charon.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\nfrom pathlib import Path\n"
            "Path(sys.argv[sys.argv.index('--dest-file') + 1]).write_text('fresh')\n"
        )
        charon.chmod(0o755)
        shutil.copy2(charon, tools / "charon-driver")
        aeneas = tools / "aeneas"
        aeneas.write_text(
            "#!/usr/bin/env python3\n"
            "import os, sys\nfrom pathlib import Path\n"
            "out = Path(sys.argv[sys.argv.index('-dest') + 1])\n"
            "for name in ('Types', 'Funs', 'FunsExternal_Template', 'TypesExternal_Template'):\n"
            "    (out / (name + '.lean')).write_text(os.environ.get('GENERATED_TEXT', 'fresh'))\n"
            "extra = os.environ.get('EXTRA_GENERATED_FILE')\n"
            "if out.name == 'Gf2Algebra' and extra:\n"
            "    (out / extra).write_text('fresh')\n"
        )
        aeneas.chmod(0o755)
        for crate in ("Gf2Core", "Gf2Algebra"):
            (root / "proofs" / crate).mkdir(parents=True)
        (root / "proofs/Gf2Core/FunsExternal.lean").write_text("handwritten")

        def git(*args):
            subprocess.run(["git", "-C", root, *args], check=True, capture_output=True)

        def commit():
            git("add", "proofs")
            git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-m", "extraction")

        def verify(*args, **env):
            return subprocess.run(
                ["bash", scripts / SCRIPT.name, *args], cwd=root,
                env=dict(os.environ, LEAN_TOOLS_DIR=str(tools.parent), **env),
                capture_output=True, text=True, check=False,
            )

        git("init", "-q")
        return verify, commit

    def test_cargo_check_builds_extracted_crates_under_the_extraction_cfg(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            shutil.copyfile(SCRIPT, root / "scripts/verify-lean.sh")
            stub = root / "bin"
            stub.mkdir()
            cargo = stub / "cargo"
            cargo.write_text(
                '#!/bin/sh\necho "$CARGO_TARGET_DIR|$RUSTFLAGS|$*" >> "$CARGO_LOG"\n'
            )
            cargo.chmod(0o755)
            log = root / "cargo.log"
            result = subprocess.run(
                ["bash", str(root / "scripts/verify-lean.sh"), "--cargo-check"],
                env=dict(os.environ, PATH=f"{stub}:{os.environ['PATH']}",
                         CARGO_LOG=str(log), CARGO_TARGET_DIR=str(root / "t"), RUSTFLAGS=""),
                text=True, capture_output=True, check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            core, algebra, coding = log.read_text().splitlines()
            self.assertIn("crates/gf2-core/Cargo.toml --no-default-features -- --cfg=verify_lean", core)
            self.assertIn("--features f5,f7 -- --cfg=verify_lean", algebra)
            self.assertIn("|--cfg=verify_lean|", algebra)
            self.assertIn("crates/gf2-coding/Cargo.toml", coding)
            self.assertNotIn("verify_lean", coding)
            for line in (core, algebra, coding):
                self.assertTrue(line.startswith(f"{root}/t/lean-cfg-check|"), line)

    def test_check_compares_all_generated_files_with_committed_extraction(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, commit = self.stub_repository(root)
            stale = root / "proofs/Gf2Algebra/Funs.lean"
            stale.write_text("stale")
            commit()
            extra = stale.with_name("New.lean")
            result = verify(EXTRA_GENERATED_FILE=extra.name)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("proofs/Gf2Algebra/Funs.lean", result.stderr)
            self.assertIn(extra.relative_to(root).as_posix(), result.stderr)
            self.assertIn("./scripts/verify-lean.sh --regenerate", result.stderr)
            self.assertEqual(stale.read_text(), "stale")
            self.assertNotIn("Lake ran", result.stdout)

            result = verify("--regenerate")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(stale.read_text(), "fresh")
            self.assertEqual((root / "proofs/Gf2Coding/Funs.lean").read_text(), "fresh")
            self.assertNotEqual(verify().returncode, 0)
            commit()
            result = verify()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Lake ran", result.stdout)

    def test_source_line_spans_do_not_decide_staleness(self):
        def extraction(span, value):
            return ("/-- [f]:\n"
                    f"    Source: 'crates/gf2-core/src/lib.rs', lines {span}; this code is generated "
                    f"from a macro invocation at: '/rustc/m.rs', lines {span} -/\n"
                    f"def f := {value}\n")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, commit = self.stub_repository(root)
            result = verify("--regenerate", GENERATED_TEXT=extraction("10:4-20:5", 1))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(
                (root / "proofs/Gf2Coding/Funs.lean").read_text(),
                "/-- [f]:\n    Source: 'crates/gf2-core/src/lib.rs'; this code is generated "
                "from a macro invocation at: '/rustc/m.rs' -/\ndef f := 1\n",
            )
            commit()
            result = verify(GENERATED_TEXT=extraction("12:0-23:1", 1))
            self.assertEqual(result.returncode, 0, result.stderr)
            result = verify(GENERATED_TEXT=extraction("10:4-20:5", 2))
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("proofs/Gf2Coding/Funs.lean", result.stderr)

    def test_missing_charon_output_cannot_reuse_previous_llbc(self):
        output = self.run_failed_extraction(charon_writes=False)
        self.assertIn("Charon did not produce", output)
        self.assertNotIn("Aeneas translation", output)

    def test_missing_aeneas_output_cannot_reuse_committed_lean(self):
        output = self.run_failed_extraction(charon_writes=True)
        self.assertIn("Aeneas failed to generate required files", output)
        self.assertNotIn("Post-processing", output)


if __name__ == "__main__":
    unittest.main()
