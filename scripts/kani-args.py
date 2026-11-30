#!/usr/bin/env python3
"""Print Kani arguments for a local or hosted gf2-core run."""

import argparse
from pathlib import Path
import re
import tomllib


CONFIG = Path(__file__).resolve().parents[1] / ".config/kani-harnesses.toml"
FILTER = re.compile(r"[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)*")


def kani_args(selection, run):
    hosted = selection.get("hosted")
    if not isinstance(hosted, dict):
        raise ValueError("missing or invalid [hosted] table")

    sets = {
        "local": selection.get("local"),
        "hosted.blocking": hosted.get("blocking"),
        "hosted.nightly": hosted.get("nightly"),
    }
    for name, filters in sets.items():
        if not isinstance(filters, list) or not filters or any(
            not isinstance(value, str) or not FILTER.fullmatch(value) for value in filters
        ):
            raise ValueError(f"missing or invalid {name} set (expected a nonempty array of Rust path fragments)")

    runs = {
        "local": sets["local"],
        "blocking": sets["local"] + sets["hosted.blocking"],
        "nightly": sets["hosted.nightly"],
    }
    args = ["-p", "gf2-core"]
    if run != "nightly":
        args.append("--no-default-features")
    for value in runs[run]:
        args.extend(("--harness", value))
    return args


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", choices=("local", "blocking", "nightly"))
    options = parser.parse_args()
    try:
        with CONFIG.open("rb") as file:
            selection = tomllib.load(file)
        args = kani_args(selection, options.run)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{CONFIG.name}: {error}\n")
    print(" ".join(args))


if __name__ == "__main__":
    main()
