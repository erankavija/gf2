"""Compares the documented features of every timed gf2 executable with Cargo's resolution."""

import json
from pathlib import Path
import re
import shlex
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

from timed_build import REFUSED_FEATURE

ROOT = Path(__file__).resolve().parents[2]
PAGE = ROOT / "docs/reference/performance-evidence.md"
# Cargo gives a package's dev-dependencies to these targets.
DEV_TARGETS = ("bench", "example")


def section(text, title):
    return text.split(f"\n## {title}\n", 1)[1].split("\n## ", 1)[0]


def rows(text):
    """Return the (comparison, Cargo selection, crates, calling thread) cells of the table."""
    lines = [line for line in section(text, "Timed gf2 executables").splitlines()
             if line.startswith("| [")]
    return [tuple(cell.strip() for cell in line.strip("|").split(" | ")) for line in lines]


def selection(cell):
    """Split the Cargo selection of a row, its first code span, into its options."""
    words = shlex.split(re.match(r"`([^`]+)`", cell)[1])
    return {name.removeprefix("--"): value for name, value in zip(words[::2], words[1::2], strict=True)}


def edited_tree(directory):
    """Extract HEAD as `cutover.sh` does and take `test-support` from its manifests."""
    archive = subprocess.run(["git", "archive", "HEAD"], cwd=ROOT, check=True, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-C", directory], input=archive, check=True)
    (Path(directory) / "crates/gf2-coding/examples" / "bch_cutover.rs").write_text("fn main() {}\n")
    lookup = subprocess.run(["git", "ls-files", "--", ":(glob)**/repository_files.py"], cwd=ROOT,
                            check=True, capture_output=True, text=True).stdout.strip()
    tool = subprocess.run([sys.executable, "-B", lookup, "file", "d37_build.py"], cwd=ROOT,
                          check=True, capture_output=True, text=True).stdout.strip()
    sys.path.insert(0, str((ROOT / tool).parent))
    from d37_build import drop_test_support
    drop_test_support(Path(directory))
    return Path(directory)


def cargo(root, *arguments):
    run = subprocess.run(["cargo", *arguments], cwd=root, capture_output=True, text=True)
    if run.returncode:
        raise AssertionError(f"cargo {shlex.join(arguments)}: {run.stderr}")
    return run.stdout


def carriers(options, root=ROOT):
    """Return the gf2 crates that Cargo resolves with the feature for one target."""
    kind = next(kind for kind in ("bin", *DEV_TARGETS) if kind in options)
    manifest = options.get("manifest-path", "Cargo.toml")
    packages = json.loads(cargo(root, "metadata", "--locked", "--no-deps", "--format-version", "1",
                                "--manifest-path", manifest))["packages"]
    if "-p" in options:
        packages = [package for package in packages if package["name"] == options["-p"]]
    if not any(target["name"] == options[kind] and kind in target["kind"]
               for package in packages for target in package["targets"]):
        raise AssertionError(f"{manifest} has no {kind} {options[kind]}")
    tree = cargo(root, "tree", "--locked", "--manifest-path", manifest,
                 "--edges", "normal,dev" if kind in DEV_TARGETS else "normal",
                 "--prefix", "none", "--format", "{p}\t{f}",
                 *(("-p", options["-p"]) if "-p" in options else ()),
                 *(("--features", options["features"]) if "features" in options else ()))
    return {line.split()[0] for line in tree.splitlines() if line.startswith("gf2-")
            and REFUSED_FEATURE in line.split("\t")[1].removesuffix(" (*)").split(",")}


class TimedFeatures(unittest.TestCase):
    def setUp(self):
        self.text = PAGE.read_text()

    def test_every_row_states_what_cargo_resolves(self):
        table = rows(self.text)
        self.assertTrue(table)
        for comparison, target, crates, _ in table:
            with self.subTest(comparison):
                stated = set(re.findall(r"`([^`]+)`", crates))
                self.assertEqual(crates == "none", not stated, crates)
                if "drop_test_support" in target:
                    with TemporaryDirectory() as directory:
                        resolved = carriers(selection(target), edited_tree(directory))
                else:
                    resolved = carriers(selection(target))
                self.assertEqual(stated, resolved)

    def test_every_comparison_entry_has_a_row(self):
        entries = set(re.findall(r'<a id="([^"]+)"></a>', section(self.text, "Comparisons")))
        self.assertTrue(entries)
        linked = {anchor for comparison, *_ in rows(self.text)
                  for anchor in re.findall(r"\]\(#([^)]+)\)", comparison)}
        self.assertEqual(entries - linked, set())

    def test_an_unknown_target_is_an_error(self):
        with self.assertRaisesRegex(AssertionError, "has no bin absent"):
            carriers(selection("`-p gf2-core --bin absent`"))


if __name__ == "__main__":
    unittest.main()
