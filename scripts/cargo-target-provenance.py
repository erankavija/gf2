#!/usr/bin/env python3
"""Refuse a CI verdict when Cargo could reuse a foreign worktree's library.

Cost is linear in directory entries, member dep-info and potentially fresh
member library bytes. File mtimes are cached and each colliding unit reports once.
"""

from functools import cache
import json
import mmap
import os
from pathlib import Path
import re
import subprocess
import sys


@cache
def mtime(path):
    try:
        return path.stat().st_mtime_ns
    except FileNotFoundError:
        return None


def newest_source(dep_info, workspace, roots):
    try:
        with dep_info.open("rb") as info:
            # rustc's first rule lists every input, escaping spaces with a backslash.
            inputs = info.readline().rstrip(b"\n").partition(os.fsencode(dep_info.name) + b": ")[2]
    except FileNotFoundError:
        return None
    newest = None
    for name in re.findall(rb"(?:\\ |[^ ])+", inputs):
        path = Path(os.fsdecode(name.replace(b"\\ ", b" ")))
        # Clippy also records absolute paths to workspace configuration inputs.
        if path.is_absolute():
            for root in roots:
                if path.is_relative_to(root):
                    path = path.relative_to(root)
                    break
        stamp = mtime(workspace / path)
        if stamp is None:
            return None
        newest = stamp if newest is None else max(newest, stamp)
    return newest


def member_units(storage, packages):
    libraries = {lib for libs in packages.values() for lib in libs}
    directories = [(deps, libraries) for deps in storage.glob("*/deps")]
    # Cargo 1.100 also writes intermediates into package- and unit-specific directories.
    for package in storage.glob("*/build/*"):
        if package.name in packages:
            directories.extend((out, packages[package.name]) for out in package.glob("*/out"))

    for directory, names in directories:
        units = {}
        for file in directory.glob("lib*-*.*"):
            if file.suffix in {".rlib", ".rmeta"}:
                unit = file.stem.removeprefix("lib")
                name, _, digest = unit.rpartition("-")
                if name in names and re.fullmatch("[0-9a-f]+", digest):
                    units.setdefault(unit, []).append(file)
        for unit, artifacts in units.items():
            yield directory / (unit + ".d"), artifacts


def check_provenance():
    metadata = json.loads(
        subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"])
    )
    workspace = Path(metadata["workspace_root"])
    worktrees = subprocess.check_output(
        ["git", "-C", workspace, "worktree", "list", "--porcelain", "-z"]
    )
    roots = sorted(
        (line.removeprefix(b"worktree ") for line in worktrees.split(b"\0")
         if line.startswith(b"worktree ")),
        key=len, reverse=True,
    )
    current = os.fsencode(workspace)
    if not any(root != current for root in roots):
        return
    # Match the complete cwd string (rustc metadata or NUL-terminated debug info).
    # A parent directory is only a prefix, even after Git prunes the nested worktree.
    pattern = re.compile(b"(?:" + b"|".join(map(re.escape, roots)) + rb")(?=[\xc1\x00])")
    root_paths = [Path(os.fsdecode(root)) for root in roots]
    members = set(metadata["workspace_members"])
    lib_kinds = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
    packages = {
        p["name"]: {t["name"] for t in p["targets"] if lib_kinds.intersection(t["kind"])}
        for p in metadata["packages"] if p["id"] in members
    }
    storage = {Path(metadata[key]).resolve() for key in ("target_directory", "build_directory")}
    collisions = []
    for location in sorted(storage):
        for dep_info, artifacts in member_units(location, packages):
            newest = newest_source(dep_info, workspace, root_paths)
            for artifact in artifacts:
                stat = artifact.stat()
                if not stat.st_size or (newest is not None and newest > stat.st_mtime_ns):
                    continue
                with artifact.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
                    foreign = next((m[0] for m in pattern.finditer(data) if m[0] != current), None)
                if foreign:
                    collisions.append(f"  {artifact} (from {os.fsdecode(foreign)})")
                    break
    if collisions:
        raise ValueError(
            f"Cargo artifact collision for {workspace}:\n" + "\n".join(collisions)
            + "\nRemove the listed artifacts, or clean the affected packages, and rerun."
        )


if __name__ == "__main__":
    try:
        check_provenance()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"ERROR: cargo-ci target preflight refused to issue a verdict: {error}")
