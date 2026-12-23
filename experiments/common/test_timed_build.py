"""Builds a small workspace with the real Cargo to check the feature refusal."""

import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import unittest

import accepted_builds
import timed_build

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = '[package]\nname = "{name}"\nversion = "0.0.0"\nedition = "2021"\n'


class TimedBuildTest(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.write("Cargo.toml", '[workspace]\nmembers = ["kernels", "core", "coding", "timed", "observing"]\nresolver = "2"\n')
        self.write("kernels/Cargo.toml", MANIFEST.format(name="gf2-kernels-simd")
                   + "[features]\ntest-support = []\n")
        self.write("kernels/src/lib.rs", "")
        self.write("core/Cargo.toml", MANIFEST.format(name="gf2-core")
                   + '[dependencies]\ngf2-kernels-simd = { path = "../kernels" }\n'
                   + "[features]\nbench-seed = []\ntest-support = ['bench-seed']\n"
                   + "kernel-support = ['gf2-kernels-simd/test-support']\n")
        self.write("core/src/lib.rs", "")
        self.write("coding/Cargo.toml", MANIFEST.format(name="gf2-coding") + "[features]\ntest-support = []\n")
        self.write("coding/src/lib.rs", "")
        dependency = '[{table}]\ngf2-core = {{ path = "../core", features = ["{feature}"] }}\n'
        self.write("timed/Cargo.toml", MANIFEST.format(name="timed")
                   + dependency.format(table="dependencies", feature="bench-seed")
                   + 'gf2-coding = { path = "../coding", optional = true }\n'
                   + "[features]\ntest-support = ['gf2-core/test-support']\n"
                   + "kernel-support = ['gf2-core/kernel-support']\n"
                   + "coding = ['dep:gf2-coding']\n"
                   + "coding-support = ['coding', 'gf2-coding/test-support']\n")
        self.write("timed/src/main.rs", "fn main() {}")
        self.write("timed/examples/cell.rs", "fn main() {}")
        self.write("observing/Cargo.toml", MANIFEST.format(name="observing")
                   + dependency.format(table="dependencies", feature="test-support"))
        self.write("observing/src/main.rs", "fn main() {}")
        self.options = dict(cwd=self.root, stderr=subprocess.DEVNULL, env=dict(
            os.environ, CARGO_TARGET_DIR=str(self.root / "target"), CARGO_NET_OFFLINE="true"))
        subprocess.run(["cargo", "generate-lockfile"], check=True, **self.options)
        self.timed = self.root / "target/release/timed"

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def build(self, *arguments):
        return timed_build.build(arguments, **self.options)

    def test_an_accepted_build_records_its_features_and_digest(self):
        executables = self.build("-p", "timed", "--bins", "--example", "cell")
        self.assertEqual({path.name for path in executables}, {"timed", "cell"})
        for path in executables:
            self.assertEqual(timed_build.accepted_build(path), dict(
                sha256=timed_build.digest(path), gf2_core_features=[["bench-seed"]],
                gf2_kernels_simd_features=[[]], gf2_coding_features=[]))
        self.assertEqual(self.build("-p", "timed"), [self.timed])
        timed_build.accepted_build(self.timed)

    def test_the_feature_is_refused_however_it_arrives(self):
        for arguments in (("-p", "timed", "--features", "test-support"), ("-p", "timed", "-p", "observing")):
            with self.subTest(arguments):
                self.build("-p", "timed")
                with self.assertRaisesRegex(timed_build.RefusedBuild, "built with test-support"):
                    self.build(*arguments)
                with self.assertRaisesRegex(timed_build.RefusedBuild, "missing"):
                    timed_build.accepted_build(self.timed)
        self.write("timed/Cargo.toml", (self.root / "timed/Cargo.toml").read_text()
                   + '[dev-dependencies]\ngf2-core = { path = "../core", features = ["test-support"] }\n')
        self.build("-p", "timed", "--bins")
        with self.assertRaisesRegex(timed_build.RefusedBuild, "built with test-support"):
            self.build("-p", "timed", "--example", "cell")

    def test_the_other_crates_are_held_to_the_same_refusal(self):
        for crate, feature in (("gf2-kernels-simd", "kernel-support"), ("gf2-coding", "coding-support")):
            with self.subTest(crate):
                self.build("-p", "timed")
                with self.assertRaisesRegex(timed_build.RefusedBuild,
                                            f"{crate} was built with test-support"):
                    self.build("-p", "timed", "--features", feature)
                with self.assertRaisesRegex(timed_build.RefusedBuild, "missing"):
                    timed_build.accepted_build(self.timed)

    def test_a_build_with_gf2_coding_records_its_features(self):
        self.build("-p", "timed", "--features", "coding")
        self.assertEqual(timed_build.accepted_build(self.timed)["gf2_coding_features"], [[]])

    def test_a_record_without_the_features_of_a_crate_is_refused(self):
        for crate in ("gf2-kernels-simd", "gf2-coding"):
            with self.subTest(crate):
                self.build("-p", "timed")
                path = timed_build.record_path(self.timed)
                record = json.loads(path.read_text())
                del record[f"{crate.replace('-', '_')}_features"]
                path.write_text(json.dumps(record))
                with self.assertRaisesRegex(timed_build.RefusedBuild, f"no {crate} features"):
                    timed_build.accepted_build(self.timed)

    def test_an_executable_replaced_by_another_cargo_command_is_refused(self):
        self.build("-p", "timed")
        shutil.copy2(shutil.which("true"), self.timed)
        with self.assertRaisesRegex(timed_build.RefusedBuild, "changed after its accepted build"):
            timed_build.accepted_build(self.timed)

    def test_a_harness_states_the_features_of_accepted_builds_only(self):
        self.build("-p", "timed")
        self.assertEqual(accepted_builds.statement(self.timed),
                         f"{self.timed}: built without test-support: "
                         "gf2-core [bench-seed], gf2-kernels-simd [], gf2-coding []")
        timed_build.record_path(self.timed).unlink()
        with self.assertRaisesRegex(timed_build.RefusedBuild, "missing"):
            accepted_builds.statement(self.timed)

    def test_a_build_without_gf2_core_is_refused(self):
        with self.assertRaisesRegex(timed_build.RefusedBuild, "no gf2-core unit"):
            timed_build.check(dict(gf2_core_features=[], gf2_kernels_simd_features=[],
                                   gf2_coding_features=[]))


class GfpnCompareFeatures(unittest.TestCase):
    """Resolves the workspace's own manifests without compiling them."""

    def features(self, crate, *arguments):
        tree = subprocess.run(
            ["cargo", "tree", "--locked", "-p", "gfpn-compare", "-e", "normal,dev",
             "--prefix", "none", "--format", "{p}\t{f}", *arguments],
            cwd=ROOT, check=True, capture_output=True, text=True).stdout
        return {feature for line in tree.splitlines() if line.startswith(f"{crate} ")
                for feature in line.split("\t")[1].removesuffix(" (*)").split(",")}

    def test_only_the_probe_feature_brings_test_support(self):
        self.assertNotIn("test-support", self.features("gf2-kernels-simd"))
        timed = self.features("gf2-core")
        self.assertIn("bench-seed", timed)
        self.assertNotIn("test-support", timed)
        self.assertIn("test-support", self.features("gf2-core", "--features", "test-support"))


if __name__ == "__main__":
    unittest.main()
