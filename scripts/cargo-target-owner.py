#!/usr/bin/env python3
# Checks Cargo target ownership before CI and maintains .cargo-ci-workspace in the target.
# Exits 0 when the target is accepted or 1 when ownership cannot be verified.

import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys


def check_target_owner():
    metadata = json.loads(
        subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"])
    )
    workspace = Path(metadata["workspace_root"]).resolve()
    target = Path(metadata["target_directory"]).resolve()
    owner_file = target / ".cargo-ci-workspace"

    target.mkdir(parents=True, exist_ok=True)
    # Serialize the first claim so two checkouts cannot both accept an empty target.
    fd = os.open(target, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        if target != workspace / "target":
            if owner_file.exists():
                owner = owner_file.read_text().removesuffix("\n")
                if owner != str(workspace):
                    raise ValueError(
                        f"Cargo target collision at {str(target)!r}: "
                        f"owned by {owner!r}, requested by {str(workspace)!r}"
                    )
                return
            # Legacy artifacts in an external target may come from any checkout.
            if any(target.iterdir()):
                raise ValueError(
                    f"Cargo target {str(target)!r} has an unknown owner "
                    f"and cannot be used by {str(workspace)!r}"
                )
        # A per-worktree cache seed can carry a foreign owner record.
        owner_file.write_text(f"{workspace}\n")
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        check_target_owner()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"ERROR: cargo-ci target preflight refused to issue a verdict: {error}")
