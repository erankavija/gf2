#!/usr/bin/env python3
"""State the features of timed executables, for a harness to print beside its results.

    accepted_builds.py EXECUTABLE...

prints one line per executable with the features that `timed_build.py` recorded
for each checked crate. It fails on an executable without a matching record.
"""

import sys

import timed_build


def statement(executable):
    """Return the checked features of one accepted executable."""
    record = timed_build.accepted_build(executable)
    crates = (f"{crate} [{' | '.join(','.join(unit) for unit in record[field])}]"
              for crate, field in timed_build.FEATURE_FIELDS.items())
    return f"{executable}: built without {timed_build.REFUSED_FEATURE}: {', '.join(crates)}"


if __name__ == "__main__":
    try:
        print(*map(statement, sys.argv[1:]), sep="\n")
    except timed_build.RefusedBuild as refusal:
        sys.exit(f"accepted_builds.py: {refusal}")
