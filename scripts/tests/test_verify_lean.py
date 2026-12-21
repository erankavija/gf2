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
            verify, commit = self.stub_repository(root)
            binaries = root / "tools/bin"
            if not charon_writes:
                (binaries / "charon").write_text("#!/bin/sh\nexit 0\n")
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
                for name in ("Types.lean", "Funs.lean", "FunsExternal_Template.lean",
                             "TypesExternal_Template.lean", "FunsExternal.lean"):
                    path = generated / name
                    path.write_text("stale")
                    snapshots[path] = path.read_bytes()
            commit()
            result = verify()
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
        lake.write_text(
            "#!/bin/sh\necho 'Lake ran'\n"
            "if [ -n \"${EDIT_PROOF:-}\" ]; then\n"
            "  echo changed > \"$EDIT_PROOF\"\n"
            "fi\n"
            "exit \"${LAKE_EXIT:-0}\"\n"
        )
        lake.chmod(0o755)
        tools = root / "tools/bin"
        tools.mkdir(parents=True)
        charon = tools / "charon"
        charon.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\nfrom pathlib import Path\n"
            "llbc = os.environ.get('LLBC_TEXT', os.environ.get('GENERATED_TEXT', 'fresh'))\n"
            "out = Path(sys.argv[sys.argv.index('--dest-file') + 1])\n"
            "out.write_text(llbc)\n"
            "artifact = out.with_name('lib' + out.stem + '.rlib')\n"
            "crate = Path(sys.argv[sys.argv.index('--manifest-path') + 1]).parent\n"
            "source = (crate / 'src/lib.rs').as_posix().replace(' ', r'\\ ')\n"
            "extra = os.environ.get('EXTRA_DEP_INFO', '')\n"
            "artifact.with_suffix('.d').write_text(f'{artifact}: {source} {extra}\\n')\n"
            "print(json.dumps({'reason': 'compiler-artifact', 'filenames': [str(artifact)]}))\n"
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
        (root / "proofs/Gf2Core/Proofs").mkdir()
        (root / "proofs/Gf2Core/Proofs/Defs.lean").write_text("theorem example_ : True := trivial\n")
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\nresolver = "2"\n')
        for name in ("gf2-core", "gf2-algebra", "gf2-coding"):
            crate = root / "crates" / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/lib.rs").touch()
            (crate / "Cargo.toml").write_text(f'[package]\nname = "{name}"\nversion = "0.1.0"\n')

        def git(*args):
            subprocess.run(["git", "-C", root, *args], check=True, capture_output=True)

        def commit():
            git("add", "scripts", "proofs", "crates", "Cargo.toml")
            git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-m", "extraction")

        def verify(*args, **env):
            return subprocess.run(
                ["bash", scripts / SCRIPT.name, *args], cwd=root,
                env=dict(os.environ, LEAN_TOOLS_DIR=str(tools.parent), **env),
                capture_output=True, text=True, check=False,
            )

        git("init", "-q")
        return verify, commit

    def verified_repository(self, root: Path):
        verify, commit = self.stub_repository(root)
        stamp = root / "target/charon/verified.sha256"
        result = verify("--regenerate")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(stamp.exists())
        commit()
        result = verify()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Aeneas translation", result.stdout)
        self.assertIn("Lake ran", result.stdout)
        self.assertTrue(stamp.is_file())
        return verify, commit, stamp

    def test_identical_inputs_skip_aeneas_and_lake(self):
        with tempfile.TemporaryDirectory() as directory:
            verify, _, stamp = self.verified_repository(Path(directory))
            result = verify()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Skipping Aeneas and lake", result.stdout)
            self.assertNotIn("Aeneas translation", result.stdout)
            self.assertNotIn("Lake ran", result.stdout)
            self.assertRegex(stamp.read_text(), r"^[0-9a-f]{64}\n$")

            before = stamp.read_text()
            result = verify("--regenerate", LLBC_TEXT="changed")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Aeneas translation", result.stdout)
            self.assertIn("Lake ran", result.stdout)
            self.assertEqual(stamp.read_text(), before)

    def test_gate_requires_clean_inputs_even_with_matching_stamp(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, _, _ = self.verified_repository(root)
            gate = {"JIT_GATE_KEY": "verify-lean"}
            tests = root / "crates/gf2-core/tests"
            tests.mkdir()
            (tests / "integration.rs").touch()
            result = verify(**gate)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Skipping Aeneas and lake", result.stdout)

            for name in ("lib.rs", "extra.rs"):
                with self.subTest(name=name):
                    path = root / "crates/gf2-core/src" / name
                    path.write_text("// edited\n")
                    result = verify(**gate)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(path.relative_to(root).as_posix(), result.stderr)
                    if name == "lib.rs":
                        path.write_text("")

    def test_gate_rechecks_inputs_after_lake(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, _, stamp = self.verified_repository(root)
            source = root / "crates/gf2-core/src/lib.rs"
            stamp.unlink()
            result = verify(JIT_GATE_KEY="verify-lean", EDIT_PROOF=str(source))
            self.assertIn("Lake ran", result.stdout)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(source.relative_to(root).as_posix(), result.stderr)
            self.assertFalse(stamp.exists())

    def test_changed_committed_extraction_forces_comparison(self):
        for restore_worktree in (False, True):
            with (self.subTest(restore_worktree=restore_worktree),
                  tempfile.TemporaryDirectory() as directory):
                root = Path(directory)
                verify, commit, _ = self.verified_repository(root)
                extraction = root / "proofs/Gf2Coding/Funs.lean"
                verified = extraction.read_bytes()
                extraction.write_text("stale")
                commit()
                if restore_worktree:
                    extraction.write_bytes(verified)
                result = verify()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Aeneas translation", result.stdout)
                self.assertIn("Committed Lean extraction differs", result.stderr)
                self.assertIn("proofs/Gf2Coding/Funs.lean", result.stderr)

    def test_changed_llbc_runs_full_check(self):
        with tempfile.TemporaryDirectory() as directory:
            verify, _, stamp = self.verified_repository(Path(directory))
            before = stamp.read_text()
            result = verify(LLBC_TEXT="changed")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Aeneas translation", result.stdout)
            self.assertIn("Lake ran", result.stdout)
            self.assertNotEqual(before, stamp.read_text())

    def test_uncommitted_handwritten_proof_edit_runs_lake(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, _, _ = self.verified_repository(root)
            proof = root / "proofs/Gf2Core/Proofs/Defs.lean"
            proof.write_text(proof.read_text() + "-- edited\n")
            result = verify()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("Skipping Aeneas and lake", result.stdout)
            self.assertIn("Lake ran", result.stdout)

    def test_tool_binary_edit_runs_lake(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, _, _ = self.verified_repository(root)
            binary = root / "tools/bin/aeneas"
            binary.write_bytes(binary.read_bytes() + b"# edited\n")
            result = verify()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("Skipping Aeneas and lake", result.stdout)
            self.assertIn("Lake ran", result.stdout)

    def test_failed_check_clears_previous_stamp(self):
        with tempfile.TemporaryDirectory() as directory:
            verify, _, stamp = self.verified_repository(Path(directory))
            result = verify(LLBC_TEXT="changed", LAKE_EXIT="1")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Lake ran", result.stdout)
            self.assertFalse(stamp.exists())

    def test_input_changed_by_lake_leaves_no_stamp(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            verify, _, stamp = self.verified_repository(root)
            proof = root / "proofs/Gf2Core/Proofs/Defs.lean"
            result = verify(LLBC_TEXT="changed", EDIT_PROOF=str(proof))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Lake ran", result.stdout)
            self.assertEqual(result.stdout.count("Inputs changed during the check."), 1)
            self.assertFalse(stamp.exists())

    def test_dep_info_rejects_repo_path_outside_inputs(self):
        for args in ((), ("--regenerate",)):
            with self.subTest(args=args), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                verify, _, _ = self.verified_repository(root)
                path = root / "outside inputs.rs"
                path.touch()
                result = verify(*args, EXTRA_DEP_INFO=str(path).replace(" ", r"\ "))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(path.name, result.stderr)
                self.assertNotIn("Lake ran", result.stdout)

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

    def test_inputs_list_source_trees_manifests_and_build_scripts(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            scripts.mkdir()
            shutil.copyfile(SCRIPT, scripts / SCRIPT.name)
            crates = Path("crates")
            build_support = crates / "build-support"
            (root / "Cargo.toml").write_text(
                '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n'
                f'[workspace.dependencies]\nbuild-support = {{ path = "{build_support}" }}\n'
            )
            for name in ("gf2-core", "gf2-algebra", "gf2-coding", "build-support", "dev-support"):
                crate = root / "crates" / name
                (crate / "src").mkdir(parents=True)
                (crate / "src/lib.rs").touch()
                manifest = f'[package]\nname = "{name}"\nversion = "0.1.0"\n'
                if name == "gf2-core":
                    manifest += (
                        'build = "codegen.rs"\n'
                        '[build-dependencies]\nbuild-support.workspace = true\n'
                        '[dev-dependencies]\ndev-support = { path = "../dev-support" }\n'
                    )
                    (crate / "codegen.rs").touch()
                    for target, filename in (("tests", "integration.rs"), ("benches", "speed.rs"),
                                             ("examples", "sample.rs")):
                        (crate / target).mkdir()
                        (crate / target / filename).touch()
                (crate / "Cargo.toml").write_text(manifest)

            result = subprocess.run(
                ["bash", scripts / SCRIPT.name, "--inputs"], cwd=root,
                text=True, capture_output=True, check=True,
            )
            paths = result.stdout.splitlines()
            for name in ("gf2-core", "gf2-algebra", "gf2-coding", "build-support"):
                self.assertIn(f"crates/{name}/src", paths)
                self.assertIn(f"crates/{name}/Cargo.toml", paths)
                self.assertNotIn(f"crates/{name}", paths)
            self.assertIn(str(crates / "gf2-core" / "codegen.rs"), paths)
            self.assertIn(str(crates / "dev-support" / "Cargo.toml"), paths)
            excluded = [crates / "dev-support" / "src"] + [
                crates / "gf2-core" / target for target in ("tests", "benches", "examples")
            ]
            for path in excluded:
                self.assertFalse(any(path.is_relative_to(entry)
                                     for entry in paths), paths)

    def test_linked_worktree_uses_primary_tools_and_packages(self):
        with tempfile.TemporaryDirectory() as directory:
            primary = Path(directory) / "primary"
            primary.mkdir()
            verify, commit = self.stub_repository(primary)
            (primary / "proofs/lean-toolchain").write_text("test-toolchain\n")
            (primary / "proofs/lake-manifest.json").write_text("{}\n")
            (primary / "proofs/.gitignore").write_text("/.lake/\n")
            target = primary / "target"
            target.mkdir()
            shutil.copytree(primary / "tools", target / "lean-tools")
            packages = primary / "proofs/.lake/packages"
            packages.mkdir(parents=True)
            lake = primary / "scripts/lake-build-strict.sh"
            lake.write_text(
                '#!/bin/sh\n'
                'packages="$(dirname "$0")/../proofs/.lake/packages"\n'
                'if [ -n "${EXPECTED_PACKAGES:-}" ]; then\n'
                '  test "$(readlink "$packages")" = "$EXPECTED_PACKAGES"\n'
                'else\n'
                '  test -d "$packages"\n'
                'fi\n'
            )
            result = verify("--regenerate")
            self.assertEqual(result.returncode, 0, result.stderr)
            commit()
            checkout = Path(directory) / "linked"
            subprocess.run(["git", "-C", primary, "worktree", "add", "--detach", checkout],
                           check=True, capture_output=True)
            env = os.environ.copy()
            env.pop("LEAN_TOOLS_DIR", None)
            command = ["bash", checkout / "scripts/verify-lean.sh"]
            result = subprocess.run(command, cwd=primary,
                                    env=dict(env, EXPECTED_PACKAGES=str(packages)),
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertFalse((checkout / "proofs/.lake/packages").is_symlink())

            local = checkout / "target/lean-tools"
            shutil.copytree(primary / "tools", local)
            (local / "bin/charon").write_text("#!/bin/sh\necho 'local selected' >&2\nexit 42\n")
            result = subprocess.run(command, cwd=checkout, text=True, capture_output=True, env=env)
            self.assertEqual(result.returncode, 42, result.stdout + result.stderr)
            self.assertIn("local selected", result.stderr)

            charon = primary / "tools/bin/charon"
            charon.write_text("#!/bin/sh\necho 'override selected' >&2\nexit 41\n")
            result = subprocess.run(command, cwd=checkout, text=True, capture_output=True,
                                    env=dict(env, LEAN_TOOLS_DIR=str(primary / "tools")))
            self.assertEqual(result.returncode, 41, result.stdout + result.stderr)
            self.assertIn("override selected", result.stderr)

    def test_missing_tools_preserve_inherited_cleanup_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / "scripts"
            scripts.mkdir()
            shutil.copyfile(SCRIPT, scripts / SCRIPT.name)
            generated = root / "generated"
            generated.mkdir()
            marker = generated / "marker"
            marker.touch()
            packages = root / "packages"
            packages.symlink_to(generated, target_is_directory=True)
            result = subprocess.run(
                ["bash", scripts / SCRIPT.name], cwd=root,
                env=dict(os.environ, LEAN_TOOLS_DIR=str(root / "missing"),
                         GENERATED_DIR=str(generated), linked_packages=str(packages)),
                text=True, capture_output=True,
            )
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn(f"missing {root}/missing/bin/charon", result.stdout)
            with self.subTest(path=marker):
                self.assertTrue(marker.is_file())
            with self.subTest(path=packages):
                self.assertTrue(packages.is_symlink())

    def test_bare_repository_without_local_tools_falls_back_to_checkout(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            bare = root / "bare.git"
            checkout = root / "linked"
            subprocess.run(["git", "init", "--bare", bare], check=True, capture_output=True)
            subprocess.run(["git", "-C", bare, "worktree", "add", "--orphan", "-b", "test", checkout],
                           check=True, capture_output=True)
            scripts = checkout / "scripts"
            scripts.mkdir()
            shutil.copyfile(SCRIPT, scripts / SCRIPT.name)
            env = os.environ.copy()
            env.pop("LEAN_TOOLS_DIR", None)
            result = subprocess.run(["bash", scripts / SCRIPT.name], cwd=checkout, env=env,
                                    text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(f"missing {checkout}/target/lean-tools/bin/charon", result.stdout)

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
