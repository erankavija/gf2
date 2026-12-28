"""Synthetic OSD build projections. No Cargo invocation or campaign."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_campaign as build


class BuildInputs(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.target = self.root / "build"
        self.host = "x86_64-unknown-linux-gnu"
        self.pkg = "registry+https://registry.invalid/index#shared@0.1.0"
        self.package = {"name": "shared", "version": "0.1.0",
                        "source": self.pkg.split("#")[0], "checksum": "a" * 64}

    def artifact(self, features, role, kind="lib"):
        base = self.target if role == "host" else self.target / self.host
        return dict(reason="compiler-artifact", package_id=self.pkg,
                    target={"kind": [kind], "name": "shared"},
                    manifest_path=str(self.root / "Cargo.toml"),
                    filenames=[str(base / "release" / "shared.rlib")],
                    features=features, fresh=False)

    def units(self, *artifacts):
        return build.cargo_units(artifacts, self.root, self.target, self.host, [self.package])

    def test_feature_swap_and_selected_package_digest_matter(self):
        host = self.artifact(["a"], "host")
        target = self.artifact(["b"], "target")
        first = self.units(host, target)
        self.assertEqual(self.units(target, host), first)
        host["features"], target["features"] = target["features"], host["features"]
        self.assertNotEqual(self.units(host, target), first)
        host["features"], target["features"] = target["features"], host["features"]
        self.package["checksum"] = "b" * 64
        self.assertNotEqual(self.units(host, target), first)
        macro = self.artifact([], "host", "proc-macro")
        self.assertNotEqual(self.units(host), self.units(macro))

    def test_cached_unknown_or_unwrapped_is_not_assumed(self):
        unit = self.artifact(["a"], "host")
        with self.assertRaises(build.RefusedBuild):
            self.units(dict(unit, fresh=True))
        del unit["features"]
        with self.assertRaises(build.RefusedBuild):
            self.units(unit)
        for key in ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"]:
            with self.assertRaises(build.RefusedBuild):
                build.build_environment(self.target, {key: "another-wrapper"})

    def test_effective_flags_and_dependency_bindings(self):
        dependency = self.target / "libshared-081.something"
        bindings = {"libshared-081": "shared 0.1.0"}
        def flags(base, cfg="algorithm_a"):
            arguments = ["--crate-name", "example", "src/lib.rs", "--edition=2021",
                         "--out-dir", str(base), "--extern", f"alias={base / dependency.name}",
                         "-C", "metadata=" + base.name, "--cfg", cfg, "-C", "opt-level=3"]
            return build.effective_flags(arguments, bindings, {})
        first = flags(self.target)
        self.assertEqual(first, flags(self.root / "moved"))
        self.assertNotEqual(first, flags(self.target, "algorithm_b"))
        bindings["libshared-081"] = "shared 0.2.0"
        self.assertNotEqual(first, flags(self.target))

    def test_only_selected_units_and_compiler_inputs_count(self):
        manifest = self.root / "crate" / "Cargo.toml"
        unit = dict(self.artifact([], "target"), package_id="path+file:///unused#crate@0.1",
                    manifest_path=str(manifest))
        first = self.units(unit)
        unrelated = dict(self.package, checksum="f" * 64)
        self.assertEqual(first, build.cargo_units([unit], self.root, self.target,
                                                 self.host, [unrelated]))
        def inputs(name, compiled=b"fn a() {}", other=b"fn b() {}", asset=b"data", setting="1"):
            root = self.root / name
            root.mkdir()
            (root / "a.rs").write_bytes(compiled)
            (root / "b.rs").write_bytes(other)
            (root / "fixture").write_bytes(asset)
            info = root / "unit.d"
            info.write_text(f"unit: a.rs fixture\n\n# env-dep:SETTING={setting}\n")
            return build.dep_inputs(info, root, root, None, True, {})
        source = inputs("original")
        self.assertEqual(source, inputs("relocated"))
        self.assertEqual(source, inputs("unselected", other=b"fn c() {}"))
        self.assertNotEqual(source, inputs("comment", compiled=b"fn a() {} // note"))
        self.assertNotEqual(source, inputs("included", asset=b"other"))
        self.assertNotEqual(source, inputs("environment", setting="2"))

    def test_projection_follows_actual_compiler_and_selected_sources(self):
        def project(name, metadata, extra_inputs=False, source="fn main() {}"):
            root = self.root / name
            target = root / "out"
            out = target / self.host / "release"
            out.mkdir(parents=True)
            package = self.package
            lock = "[[package]]\n" + "".join(
                f"{key} = {json.dumps(value)}\n" for key, value in package.items()
            )
            (root / "Cargo.lock").write_text(lock)
            (root / "main.rs").write_text(source)
            rng = root.parent / "registry"
            dep = self.artifact([], "target")
            dep.update(manifest_path=str(rng / "Cargo.toml"),
                       filenames=[str(out / "libshared.rlib")])
            app = dict(dep, package_id=f"path+{root.as_uri()}#app@1.0.0",
                       target={"kind": ["bin"], "name": build.BINARY},
                       manifest_path=str(root / "Cargo.toml"), filenames=[str(out / build.BINARY)])
            units = []
            for manifest, crate, filename in [(rng, "shared", "lib.rs"), (root, build.BINARY, "main.rs")]:
                args = ["--crate-name", crate, str(manifest / filename), "--target", self.host,
                        "--out-dir", str(out), "-C", "extra-filename=-" + metadata]
                if crate == build.BINARY:
                    args.extend(["--extern", f"rand_chacha08={out}/libshared-{metadata}.rlib"])
                (out / f"{crate}-{metadata}.d").write_text(f"unit: {manifest / filename}\n")
                units.append(dict(manifest=str(manifest), cwd=str(root), args=args, generated=None))
            if extra_inputs:
                units.append(units[-1])
            units.append(dict(manifest=str(rng), generated=str(out), cwd=str(root),
                              args=["--crate-name", "probe", "--out-dir", str(out),
                                    "--emit=llvm-ir", "-"]))
            result = build.projection(root, target, self.host, [app, dep], units)
            self.assertNotIn(str(root), str(result))
            return result

        first = project("one", "111")
        self.assertEqual(first[1], "0.1.0")
        self.assertEqual(first, project("two", "222"))
        self.assertNotEqual(first, project("comment", "333", source="fn main() {} // note"))
        with self.assertRaises(build.RefusedBuild):
            project("unexpected-unit", "444", extra_inputs=True)

    def test_compiler_records_inputs_of_renamed_macros(self):
        source = self.root / "lib.rs"
        part = self.root / "part.rs"
        info = self.root / "lib.d"
        source.write_text("""#![crate_type = "lib"]
use std::{env as read, include as paste, option_env as maybe};
paste!("part.rs");
pub const SET: &str = read!("OSD_SET");
pub const UNSET: Option<&str> = maybe!("OSD_UNSET");
""")
        part.write_text("pub const PART: u8 = 1;")
        environment = dict(os.environ, OSD_SET="value")
        environment.pop("OSD_UNSET", None)
        subprocess.run(["rustc", f"--emit=dep-info={info}", str(source)],
                       env=environment, check=True)
        files, recorded = build.dep_inputs(info, self.root, self.root, None,
                                           True, {})
        self.assertEqual(files, [["local", "lib.rs", build.digest(source)],
                                 ["local", "part.rs", build.digest(part)]])
        self.assertEqual(recorded, ["# env-dep:OSD_SET=value", "# env-dep:OSD_UNSET"])

    def test_generated_inputs_relocate_and_keep_observable_values(self):
        def projection(parent, content, setting):
            parent.mkdir()
            source = parent / "generated.rs"
            source.write_bytes(content)
            info = parent / "unit.d"
            info.write_text(f"unit: {source}\n\n# env-dep:OUT_DIR={parent}\n"
                            f"# env-dep:VALUE={setting}\n")
            return build.dep_inputs(info, self.root, self.root, parent, True, {})
        first = projection(self.root / "one", b"const N:u8=1;", "a")
        self.assertEqual(first, projection(self.root / "two", b"const N:u8=1;", "a"))
        self.assertNotEqual(first, projection(self.root / "three", b"const N:u8=2;", "a"))
        self.assertNotEqual(first, projection(self.root / "four", b"const N:u8=1;", "b"))


if __name__ == "__main__":
    unittest.main()
