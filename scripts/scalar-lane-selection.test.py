"""Source selection and Cargo target eligibility, without a Rust build."""

from pathlib import Path
import json
import os
import subprocess
import tempfile
import unittest


class ScalarLane(unittest.TestCase):
    def test_selects_dispatch_owners_and_consumers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = {
                "src/lib.rs": '#[path = "implementation.rs"]\nmod dispatch;\nmod linear;\nmod unrelated;\n',
                "src/implementation.rs": '''pub fn contract() {
    if cfg!(all(test, feature = "simd")) {}
}
impl Field for Prime {
    fn try_product() -> bool { false }
}''',
                "src/linear.rs": "fn multiply() { F::try_product(); }",
                "src/unrelated.rs": '// #[cfg(feature = "simd")]\n',
                "tests/shared.rs": '#[cfg(not(feature = "simd"))]\nfn expect_scalar() {}',
                "tests/portable/main.rs": '#[path = "../shared.rs"]\nmod contract;',
                "tests/caller.rs": "fn test_dispatch() { operations::contract(); }",
                "tests/feature_only.rs": '#![cfg(all(feature = "simd", test))]\n',
                "tests/other.rs": '#[target_feature(enable = "avx2")]\nfn kernel() {}',
                "tests/equivalence.rs": "mod simd_equiv;\n",
            }
            targets = []
            for name, source in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source)
            for name, path, required in [
                ("example", "src/lib.rs", []),
                ("renamed", "tests/portable/main.rs", ["support"]),
                ("caller", "tests/caller.rs", []),
                ("other", "tests/other.rs", []),
                ("feature_only", "tests/feature_only.rs", []),
                ("equivalence", "tests/equivalence.rs", []),
                ("unavailable", "tests/caller.rs", ["missing"]),
            ]:
                targets.append(dict(name=name, kind=["lib" if name == "example" else "test"],
                                    src_path=str(root / path), test=True, **{"required-features": required}))
            result = subprocess.run(
                ["python3", "-B", str(Path(__file__).with_name("scalar-lane-selection.py")),
                 "scalar lane: example v0.1.0 [support]", "example"],
                input=json.dumps({"packages": [{"name": "example", "targets": targets}]}),
                text=True, capture_output=True, check=True,
            ).stdout.splitlines()
            self.assertIn("--lib", result)
            self.assertIn("--test=renamed", result)
            self.assertIn("--test=caller", result)
            self.assertIn("--test=equivalence", result)
            self.assertNotIn("--test=other", result)
            self.assertNotIn("--test=feature_only", result)
            self.assertNotIn("--test=unavailable", result)
            self.assertIn("dispatch::", result[-1])
            self.assertIn("linear::", result[-1])
            self.assertNotIn("unrelated::", result[-1])

    def test_feature_unification_stops_before_selection(self):
        with tempfile.TemporaryDirectory() as tmp:
            cargo = Path(tmp) / "cargo"
            cargo.write_text("""#!/bin/sh
case "$1" in
metadata) echo '{"packages":[]}' ;;
tree) echo "gf2-core v0.1.0 (/fixture) [io,simd,test-support]" ;;
*) exit 42 ;;
esac
""")
            cargo.chmod(0o755)
            result = subprocess.run(
                [str(Path(__file__).with_name("scalar-lane-tests.sh")), "--list-selection"],
                env=dict(os.environ, PATH=tmp + os.pathsep + os.environ["PATH"]),
                text=True, capture_output=True,
            )
            self.assertEqual(result.returncode, 1)
            self.assertIn("scalar lane: gf2-core v0.1.0 [io,simd,test-support]", result.stdout)
            self.assertIn("resolves the simd feature", result.stderr)


if __name__ == "__main__":
    unittest.main()
