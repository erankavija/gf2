#!/usr/bin/env python3
"""Refuse a CI verdict when Cargo could reuse a foreign checkout's library.

Cost is linear in directory entries, member dep-info and potentially fresh
member library bytes. File mtimes are cached and each colliding unit reports once.

Producer recognition: rustc writes every string in crate metadata as a LEB128
byte length, the UTF-8 bytes and the sentinel 0xC1, a byte UTF-8 never contains.
Each local source file is recorded as its name, the compile's working directory
W and the path W joined with the name. Cargo compiles a workspace member from
the workspace root and names its crate root relative to that root, so the crate
root's record holds the producing root as W, immediately followed by
W + "/" + S, where S is the library target's src_path relative to the workspace
root. The crate-root suffix locates candidate paths, and their length prefixes
are decoded forward to validate both strings' boundaries. The exact pair
excludes source paths below a root, other crates' records (registry and
/rustc/<hash> sources name other files, relative to other directories) and
any other absolute string. Any producer other than this checkout's root is
foreign, whether or not Git still registers it as a worktree.
"""

from functools import cache
import json
import math
import mmap
import os
from pathlib import Path
import re
import subprocess
import sys

SENTINEL = 0xC1


@cache
def mtime(path):
    try:
        return path.stat().st_mtime_ns
    except FileNotFoundError:
        return None


def newest_source(dep_info, workspace, roots):
    """Newest input mtime: None without dep-info, infinity when an input is gone.

    Cargo rebuilds a unit whose recorded input is missing.
    """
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
            return math.inf
        newest = stamp if newest is None else max(newest, stamp)
    return newest


def leb128(data):
    value = 0
    for i, byte in enumerate(data):
        if (byte & 0x80) != (i < len(data) - 1) * 0x80:
            return None
        value |= (byte & 0x7F) << (7 * i)
    return value


def string_prefix(data, start, end):
    """Offset of the LEB128 prefix if it encodes the string at start..end."""
    length = end - start
    width = max(1, (length.bit_length() + 6) // 7)
    prefix = start - width
    if prefix >= 0 and data[end] == SENTINEL and leb128(data[prefix:start]) == length:
        return prefix
    return None


def producers(data, crate_root):
    """Working directories of records whose path is <W>/<crate_root>."""
    marker = b"/" + crate_root + bytes([SENTINEL])
    found = set()
    at = data.find(marker)
    while at >= 0:
        end = at + len(marker) - 1
        start = data.find(b"/", max(0, at - 65536), at)
        while start >= 0:
            prefix = string_prefix(data, start, end)
            if prefix is not None:
                root_end = prefix - 1
                root_start = root_end - (at - start)
                if root_start >= 0 and string_prefix(data, root_start, root_end) is not None:
                    root = data[start:at]
                    if data[root_start:root_end] == root:
                        found.add(root)
            start = data.find(b"/", start + 1, at)
        at = data.find(marker, at + 1)
    return found


def profile_dirs(storage):
    """`<storage>/<profile>` and, for an explicit target, `<storage>/<triple>/<profile>`."""
    children = [child for child in storage.glob("*") if child.is_dir()]
    nested = [child for child in children if any(child.glob("*/deps")) or any(child.glob("*/build"))]
    if not nested:
        return children
    # Names other than known triples are nested target directories Cargo never reads.
    triples = set(subprocess.check_output(["rustc", "--print", "target-list"], text=True).split())
    configured = os.environ.get("CARGO_BUILD_TARGET")
    if configured:
        triples.add(Path(configured).stem)
    return children + [
        profile for child in nested if child.name in triples
        for profile in child.glob("*") if profile.is_dir()
    ]


def member_units(storage, packages):
    libraries = {lib: src for libs in packages.values() for lib, src in libs.items()}
    directories = []
    for profile in profile_dirs(storage):
        directories.append((profile / "deps", libraries))
        # Cargo 1.100 also writes intermediates into package- and unit-specific directories.
        for package in profile.glob("build/*"):
            if package.name in packages:
                directories.extend((out, packages[package.name]) for out in package.glob("*/out"))

    for directory, names in directories:
        units = {}
        for file in directory.glob("lib*-*.*"):
            if file.suffix in {".rlib", ".rmeta"}:
                unit = file.stem.removeprefix("lib")
                name, _, digest = unit.rpartition("-")
                if name in names and re.fullmatch("[0-9a-f]+", digest):
                    units.setdefault(unit, (names[name], []))[1].append(file)
        for unit, (crate_root, artifacts) in units.items():
            yield directory / (unit + ".d"), crate_root, artifacts


def check_provenance():
    metadata = json.loads(
        subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"])
    )
    workspace = Path(metadata["workspace_root"])
    worktrees = subprocess.check_output(
        ["git", "-C", workspace, "worktree", "list", "--porcelain", "-z"]
    )
    registered = {
        line.removeprefix(b"worktree ") for line in worktrees.split(b"\0")
        if line.startswith(b"worktree ")
    }
    current = os.fsencode(workspace)
    root_paths = sorted((Path(os.fsdecode(root)) for root in registered),
                        key=lambda p: len(p.parts), reverse=True)
    members = set(metadata["workspace_members"])
    lib_kinds = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
    packages = {
        p["name"]: {
            t["name"]: os.fsencode(Path(t["src_path"]).relative_to(workspace))
            for t in p["targets"]
            if lib_kinds.intersection(t["kind"]) and Path(t["src_path"]).is_relative_to(workspace)
        }
        for p in metadata["packages"] if p["id"] in members
    }
    storage = {Path(metadata[key]).resolve() for key in ("target_directory", "build_directory")}
    collisions = []
    for location in sorted(storage):
        for dep_info, crate_root, artifacts in member_units(location, packages):
            newest = newest_source(dep_info, workspace, root_paths)
            for artifact in artifacts:
                stat = artifact.stat()
                if not stat.st_size or (newest is not None and newest > stat.st_mtime_ns):
                    continue
                with artifact.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
                    foreign = sorted(producers(data, crate_root) - {current})
                if not foreign:
                    continue
                # Cargo resolves inputs below the producing package against this checkout.
                fallback = [Path(os.fsdecode(root)) for root in foreign] + root_paths
                stamp = newest_source(dep_info, workspace, fallback)
                if stamp is not None and stamp > stat.st_mtime_ns:
                    continue
                origin = ", ".join(
                    os.fsdecode(root) + (" (registered worktree)" if root in registered
                                         else " (unregistered root)")
                    for root in foreign
                )
                collisions.append(f"  {artifact} from {origin}")
                break
    if collisions:
        raise ValueError(
            f"Cargo artifact collision for {workspace}:\n" + "\n".join(collisions)
            + "\nAn artifact that names a former location of this checkout, after a move"
            " or rename, is refused too.\nRemove the listed artifacts, or clean the"
            " affected packages, and rerun."
        )


if __name__ == "__main__":
    try:
        check_provenance()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"ERROR: cargo-ci target preflight refused to issue a verdict: {error}")
