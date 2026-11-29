#!/usr/bin/env python3
"""Refuses host-local paths and repository paths that do not resolve.

Enforces `@/inv/resolvable-references`. The CI contract and hosted job run
`--scope repository` on tracked text outside the store. Tracker snapshots run
`--scope tracker` under the store lock, before staging, and refuse faults in
files they would stage. Each scope selects the files that hold references.
Both scopes use the two trees for reference resolution and writer discovery
when the store is mounted. Text is searched for
paths under the repository's top-level directories, relative and inline paths,
links, Cargo path dependencies and Rust includes. A JSON, TOML or YAML file is
also parsed: a string under a path-named member (`DATA_PATH_MEMBER`) shaped
like a relative path must resolve from the repository root or the file's
directory, be ignored by git, or be a template (`TEMPLATE`, which includes an
elided `...` directory). A path under a top-level
directory, a leading-`/` link and a `./dir/name` path resolve from the root,
the last as a command spelling run there. A Markdown link, a `../` path, a
Cargo path and a Rust include resolve from their own file. An inline file
name (bare or with directories) resolves from its own directory or one
enclosing it, a `./name` from its own directory or the root. Issue prose has
no directory: its references resolve from the root, and bare names need
repository paths. A match inside the character span of a Markdown link
target, a Cargo path (a TOML basic or literal string), a Rust include or a
path-named data member's string belongs to that extractor alone; the data
check leaves to `CARGO_PATH` exactly the strings it extracts. Each reference
is normalized once, from its extractor's base, into a repository path; its
membership, store and commit lookups, ignore rules, exception match and
fault text all use that path, and an inline name's fault
names its own-directory reading. A `..` that climbs above the root resolves
nowhere: it faults as written and no ignore rule or planned path excuses it.
Every `/tmp` path in prose is host-local unless its own line writes or locks
that path. Host-local also means a user's
home or a host mount; the toolchain's own home directories and device paths
such as `/dev/null` are neither host-local nor repository paths.

A file name of an evidence kind (`EVIDENCE_NAME`: a log, a captured stream,
a receipt, or a table, patch or text dump of a kind the tree once held), bare
or with directories, in prose, in an issue description, or in any data
string, must name a tracked file or be written at run time: a name under
`target/` passes when git ignores it, a bare name passes when its line or the
line before names a `target/` location, the statement that the run writes the
file there, and a name passes that tracked code (`WRITER_SUFFIXES`) writes
(`written_names`): the name must reach a write-mode open, file create/write,
shell redirect, `tee` or `-o` in the same function or script, directly or through
a local binding or named constant. Read-only joins excuse nothing.
Calls to the named `writer_helpers` in the checker configuration count as
writes of their configured zero-based path argument by the same local rule,
without cross-function flow. Each listed helper
must have a function definition in tracked code; a missing definition is a
checker fault. Writers outside this rule need a reasoned exception.
In Markdown and issue prose the same holds for every
backticked bare file name (`BARE_INLINE`), whatever its kind, and so it does
in a JSON string under `dev/` or `experiments/` (`DATA_PROSE`), where a string
that is one file name of a known kind counts as backticked.
A bare file name used as a local Markdown link's label, with or without
backticks, resolves through that target when their base names match. A
mismatched file-name label faults; the target is checked independently.

An invariant citation `@/inv/<id>` or `@/invariant/<id>` must name an
identifier of the projection between the `jit:invariants` markers of
`AGENTS.md`, with or without the tracker store.

A tracker reference is a path under `.jit/` named in text. The data root is
`JIT_DATA_DIR` when set, otherwise `.jit` under the repository root. A linked
worktree has no store of its own and refuses a worktree-local `.jit`.
`scripts/tracker-env` sets `JIT_DATA_DIR` to the primary checkout's store.
Through that form, including in a snapshot, shared store prose is judged
against the invoking worktree's tree, which can be older than the store.
The store is mounted when the data root holds `index.json`. The files of the store
are the tracked and the untracked unignored files of the git repository that
contains the data root, whether that is the code repository or the store's own.
With the store mounted a tracker reference must name one of them or a path the
ignore rules of the store's repository cover; the code repository's ignore
rules excuse no tracker reference. Equivalent spellings, with `.` and `..`
components crossing into or out of `.jit/`, normalize to one path and so use
the same files and ignore rules. Without a store,
as on a fresh clone or a CI runner, repository scope counts the tracker
references it leaves unchecked. Tracker scope requires a mounted store.

Tracker scope scans mounted store files as `.jit/` paths wherever the data
root lies, including outside a linked worktree. Issue records are checked under
their exception entries whichever repository tracks them. In an issue record, a
tracker path in prose or a document entry resolves only against the mounted
store's files or its ignore rules. A pinned document link to a repository
path resolves in that commit's tree; its assets resolve there or in the
checkout. An unpinned
repository link, its assets and an unqualified repository path of issue prose
resolve only in the checkout.
Issue prose and a Markdown document of the store accept `<commit>:<path>`
when the prefix has 7–40 hex digits. A normalized repository path resolves in
the uniquely named ancestor commit's tree. A normalized tracker path follows
the usual store rules. Shorter prefixes retain plain-path rules. In both, a
plain repository path removed in `HEAD`'s history faults with the qualified
spelling to write.
Local branches play no part in resolution or exceptions:
references are judged as in a fresh clone at the same tree with the same store.

Every exception is an entry of `reference-exceptions.toml` beside this script,
with its reason; `path` is a glob or a list of globs. An entry with `planned`
excuses paths to come in open issues, except paths deleted or moved away in
the checkout's history (commits reachable from `HEAD`). An entry with
`history = "closed"` excuses nothing by itself; it lets a closed issue's prose
name evidence and invariants the tree no longer holds. The code holds two limits of its own. A file over
`MAX_TEXT_BYTES` (4 MiB) is not read, since no tracked text file approaches
it. A fault whose target git ignores is run output and passes, except a bare
evidence name, which has no location for the ignore rules to match; a tracker
reference answers to the ignore rules of the store's repository.
"""

from __future__ import annotations

import argparse
import ast
import fnmatch
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
from collections import Counter
from pathlib import Path

EXCEPTIONS = "scripts/reference-exceptions.toml"
MAX_TEXT_BYTES = 4 * 1024 * 1024
HOST_LOCAL = re.compile(
    r"(?:(?<![\w.*?\]}>.-])(?:/home/[a-z_][\w-]*/|/Users/[A-Za-z]\w*/|/run/user/\d"
    r"|/(?:mnt|root|data|scratch|var/tmp)/\w)"
    # The toolchain's own directories exist wherever the toolchain does.
    r"|(?<![\w.])(?:~|\$HOME|\$\{HOME\})/(?!\.cargo\b|\.rustup\b|\.elan\b)[\w.])"
    r"[\w./+=-]*"
)
HOST_LOCAL_FAULT = "host-local path "
# Every /tmp citation needs a writer or lock on its own line.
TEMP_PATH = re.compile(r"(?<![\w.-])/tmp(?![\w.-])(?:/[\w.+=-]+(?:/[\w.+=-]+)*)?/?")
TEMP_WRITER = re.compile(
    r"(?:>>?|\s-o\s+|--(?:output|out|receipt|checkpoint|log)[=\s]+"
    r"|\b(?:tee|mktemp|flock|mkdir|touch)\s+(?:-[\w]+\s+)*)\s*[`\"']?$"
)
ROOTS = r"(?:\.agents|\.cargo|\.config|\.github|\.jit|benchmarks|contrib|crates|dev|docs|experiments|packages|proofs|scripts)"
PATH_COMPONENTS = r"[\w.+=-]+(?:/[\w.+=-]+)*"
REPOSITORY_PATH = re.compile(rf"(?<![\w./+~}}-])/?({ROOTS}/{PATH_COMPONENTS})")
QUALIFIED_PATH = re.compile(
    rf"(?<![\w./+~}}-])([0-9a-fA-F]{{7,40}}):/?({PATH_COMPONENTS})/?"
)
RELATIVE_PATH = re.compile(r"(?<![\w./+-])((?:\.\./)+[\w.+=-]+(?:/[\w.+=-]+)*)")
INLINE_PATH = re.compile(r"`((?!10\.\d)[\w.+=-]+(?:/[\w.+=-]+)*/[\w+=-]+\.\w+)`")
MARKDOWN_LINK = re.compile(r"\]\((?!https?:|mailto:|#)([^)#\s]+)")
# A TOML basic or literal string; the path is the group its quote opens.
CARGO_PATH = re.compile(r"""\bpath\s*=\s*(?:"([^"\n]+)"|'([^'\n]+)')""")
JSON_TOKEN = re.compile(r'"(?:[^"\\\n]|\\.)*"|[{}\[\]:]')
TOML_TOKEN = re.compile(
    r'#[^\n]*|"""[\s\S]*?"""|' r"'''[\s\S]*?'''" r'|"(?:[^"\\\n]|\\.)*"' r"|'[^'\n]*'"
    r'|[\[\]{}=,.\n]|[^\s\[\]{}=,.#"' r"']+"
)
RUST_INCLUDE = re.compile(r"""include(?:_str|_bytes)?!\(\s*"([^"]+)"\s*\)""")
DOT_PATH = re.compile(r"(?<![\w./+-])\./([\w.+=-]+(?:/[\w.+=-]+)+)")
# A placeholder: a template character or an elided `...` directory.
TEMPLATE = re.compile(r"[<>{}*$]|(?:^|/)\.{3,}(?:/|$)")
DATA_SUFFIXES = (".json", ".toml", ".yaml", ".yml")
DATA_PATH_MEMBER = re.compile(
    r"(?i:(?:^|[_-])(?:path|dir|directory|directories|file|root|location)s?)$"
    r"|[a-z](?:Path|Dir|Directory|Directories|File|Root|Location)s?$"
)
DATA_PATH_VALUE = re.compile(r"(?:\.{1,2}/)*[\w.+=-]+(?:/[\w.+=-]+)*/?")
YAML_MEMBER = re.compile(r"""^\s*(?:-\s+)?([\w.-]+)\s*:\s*(?:(["']?)([^"'\s#]*)\2)\s*(?:#.*)?$""")
YAML_ITEM = re.compile(r"""^\s*-\s+(["']?)([^"'\s#]+)\1\s*(?:#.*)?$""")
FILE_TOKEN = re.compile(r"(?<![\w./+~$}}@:-])((?:[\w.+=-]+/)*[\w+=-][\w.+=-]*\.[A-Za-z]\w*)(?![\w/+=-])")
EVIDENCE_NAME = re.compile(r"\.(?:log|out|err|stdout|stderr|jsonl|csv|patch)$|receipt", re.IGNORECASE)
# Evidence kinds read only in backticks: prose names Markdown and text files
# of other repositories and of the author's host freely.
INLINE_EVIDENCE_NAME = re.compile(r"\.(?:md|txt)$", re.IGNORECASE)
FILE_EXTENSIONS = (
    "c|cfg|cpp|csv|css|dat|data|err|g|gp|gz|h|hip|html|ini|ipynb|js|json|jsonl|lean|lock|log|md"
    "|npy|out|patch|pdf|png|py|rs|sage|sh|sql|stderr|stdout|svg|tar|tex|toml|tsv|txt|xml|yaml|yml|zst"
)
BARE_INLINE = re.compile(rf"`([\w+=-][\w.+=-]*\.(?:{FILE_EXTENSIONS}))`")
MARKDOWN_FILE_LINK = re.compile(
    rf"\[(`?)([\w+=-][\w.+=-]*\.(?:{FILE_EXTENSIONS}))\1\]"
    r"\((?!https?:|mailto:|#)([^)#\s]+)"
)
# JSON strings under these roots carry prose and lists of file names.
DATA_PROSE = re.compile(r"(?:dev|experiments)/.*\.json$")
DATA_FILE_NAME = re.compile(rf"\.(?:{FILE_EXTENSIONS})$")
INVARIANT = re.compile(r"@/(?:inv|invariant)/([\w-]+)")
INVARIANT_PROJECTION = "AGENTS.md"
PROJECTION = re.compile(r"<!-- jit:invariants:begin -->(.*?)<!-- jit:invariants:end -->", re.DOTALL)
PROJECTED_ID = re.compile(r"^- \*\*([\w-]+)\*\*", re.MULTILINE)
STORE = ".jit"
STORE_INDEX = "index.json"
TARGET_DIR = re.compile(r"(?<![\w.-])target/")
WRITER_SUFFIXES = (".rs", ".py", ".sh", ".c", ".cpp", ".h", ".hip")
# A string literal whose last path component is a file name.
LITERAL_FILE = re.compile(r"(?:^|(?P<dir>.*)/)(?P<name>[\w+=-][\w.+=-]*\.[A-Za-z]\w*)$")
DEVICE = re.compile(r"dev/(?:null|zero|shm|stdin|stdout|stderr|fd|tty|kfd|dri|urandom|random|cpu|mem)\b")


OPEN_STATES = {"backlog", "ready", "in_progress"}
# Code resolves `../` from its working directory at run time, so the text search
# reads it in prose only; `data_faults` reads it in path-named data members.
CODE_SUFFIXES = (".rs", ".py", ".sh", ".toml", ".c", ".cpp", ".h", ".lean", ".json", ".jsonl", ".yml")


def git(root: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args], check=True, capture_output=True, text=True
    ).stdout


def resolvable_set(tracked: list[str]) -> set[str]:
    known = set(tracked)
    for path in tracked:
        parts = path.split("/")
        known.update("/".join(parts[:i]) for i in range(1, len(parts)))
    return known


def _temp_written(line: str, match: re.Match) -> bool:
    before, after = line[:match.start()], line[match.end():]
    return bool(
        TEMP_WRITER.search(before)
        or re.search(r'''\b(?:File::create|fs::write)\(\s*&?["']$''', before)
        or (
            re.search(r'''\bopen\(\s*["']$''', before)
            and re.match(r'''["']\s*,\s*(?:mode\s*=\s*)?["'][wax+][^"']*["']''', after)
        )
        or (
            re.search(r'''\bPath\(\s*["']$''', before)
            and re.match(r'''["']\)\.(?:write_text|write_bytes|touch)\(''', after)
        )
    )


def evidence_faults(
    line: str,
    before: str,
    known: set[str],
    written: frozenset[str],
    markdown: bool = False,
    base: str = "",
    files: bool = False,
    owned: list[tuple[int, int]] = (),
) -> list[str]:
    """Evidence-kind file names on `line` that name no tracked file.

    `written` holds the base names tracked code writes (`written_names`).
    `base` is the file's directory; a name with directories is returned as the
    path `_named` resolves, a bare name as written. A name under `target/` is
    returned for the caller's ignore check. A bare name is excused when
    `line` or `before` names a `target/` location. `markdown` adds every
    backticked bare file name and the backticked-only evidence kinds. `files`
    reads `line` as a data string: the Markdown names, and the whole string
    when it is one file name of a known kind (`DATA_FILE_NAME`). A name
    inside an `owned` span of `line` belongs to another extractor.
    """
    names = []
    if markdown:
        def label(match: re.Match) -> str:
            name, target = match.group(2, 3)
            if name != Path(target).name and name not in names:
                names.append(name)
            return match.group().replace(name, " " * len(name), 1)

        # Only the label is covered by the link; a separate citation of the
        # same name on this line still needs its own resolution.
        line = MARKDOWN_FILE_LINK.sub(label, line)
    matches = [(match, EVIDENCE_NAME) for match in FILE_TOKEN.finditer(line)]
    if markdown or files:
        matches += [(match, None) for match in BARE_INLINE.finditer(line)]
        matches += [(match, INLINE_EVIDENCE_NAME) for match in INLINE_PATH.finditer(line)]
    tokens = [(match.group(1), kind) for match, kind in matches if not _within(match.span(1), owned)]
    if files and FILE_TOKEN.fullmatch(line.strip()):
        tokens.append((line.strip(), DATA_FILE_NAME))
    for token, kind in tokens:
        name = token.removeprefix("./")
        # `RELATIVE_PATH` resolves a `../` name against its file.
        if RELATIVE_PATH.fullmatch(token) or TEMPLATE.search(token):
            continue
        if kind is not None and not kind.search(Path(name).name):
            continue
        if _resolves(token, base, known) or Path(name).name in written:
            continue
        if "/" not in name and (TARGET_DIR.search(line) or TARGET_DIR.search(before)):
            continue
        name = _named(token, base) or token
        if name not in names:
            names.append(name)
    return names


def faults_in(
    path: str,
    text: str,
    known: set[str],
    base: str | None = None,
    evidence: bool = True,
    written: frozenset[str] = frozenset(),
    invariants: frozenset[str] | None = None,
    owned: dict[int, list[tuple[int, int]]] | None = None,
    trees: Trees | None = None,
) -> list[str]:
    """`base` is the directory relative references resolve against.

    Passing it marks `text` as Markdown prose whatever the file's suffix.
    `evidence` false skips `evidence_faults` and the invariant check.
    `invariants` None skips the invariant check. `owned` maps a line to the
    spans of the values `data_faults` resolves there (`data_ownership`).

    A match inside the span of a Markdown link target, a Cargo path, a Rust
    include or an `owned` value belongs to that extractor alone, so each
    reference resolves once from the base its own syntax names.
    `trees` enables ancestor-qualified repository paths; `scan` passes it
    for issue records and tracker Markdown documents (`_qualified_prose`).
    """
    faults = []
    markdown = base is not None or path.endswith(".md")
    prose = markdown or not (
        path.endswith(CODE_SUFFIXES)
        or Path(path).name in {"Dockerfile", "Containerfile", ".gitignore"}
    )
    base = str(Path(path).parent) if base is None else base
    before = ""

    def unresolved(spelling: str, target: str | None) -> list[str]:
        if target is not None and target in known:
            return []
        return [f"{path}:{number}: {spelling if target is None else target}"]

    owned = owned or {}
    for number, line in enumerate(text.splitlines(), 1):
        cargo = _cargo_paths(line) if path.endswith("Cargo.toml") else []
        spans = [
            match.span(1)
            for pattern, applies in ((MARKDOWN_LINK, markdown), (RUST_INCLUDE, path.endswith(".rs")))
            if applies
            for match in pattern.finditer(line)
        ] + [span for span, _ in cargo] + owned.get(number, [])
        historical = []
        if trees is not None:
            for match in QUALIFIED_PATH.finditer(line):
                revision, spelling = match.groups()
                spelling = _trimmed(spelling)
                target = _reference("", spelling)
                historical.append(match.span())
                if target is None:
                    faults.append(f"{path}:{number}: {revision}:{spelling} — commit does not hold the path")
                elif _tracker(target):
                    faults += unresolved(spelling, target)
                elif reason := trees.prose_fault(revision, target):
                    faults.append(f"{path}:{number}: {revision}:{target} — {reason}")
            spans += historical
        if prose and evidence:
            faults += [
                f"{path}:{number}: {name}"
                for name in evidence_faults(line, before, known, written, markdown, base, owned=spans)
            ]
        if evidence and invariants is not None:
            faults += [
                f"{path}:{number}: @/inv/{name}"
                for name in INVARIANT.findall(line)
                if name not in invariants
            ]
        before = line
        host = HOST_LOCAL.search(line)
        if host is None and prose:
            host = next((m for m in TEMP_PATH.finditer(line) if not _temp_written(line, m)), None)
        if host:
            faults.append(f"{path}:{number}: {HOST_LOCAL_FAULT}{_trimmed(host[0])}")
        for match in REPOSITORY_PATH.finditer(line):
            if _within(match.span(1), spans):
                continue
            end = match.end()
            if line[end : end + 1] in ("*", "{", "<", "$"):
                continue
            # A trailing slash names the directory itself.
            spelling = _trimmed(match.group(1)).rstrip("/")
            target = _reference("", spelling)
            if target is not None and DEVICE.match(target):
                continue
            if not TEMPLATE.search(spelling):
                faults += unresolved(spelling, target)
        if path.endswith("Cargo.toml"):
            for _, dependency in cargo:
                faults += unresolved(dependency, _reference(base, dependency))
        if path.endswith(".rs"):
            for included in RUST_INCLUDE.findall(line):
                faults += unresolved(included, _reference(base, included))
        if prose:
            # A `./` path in prose is a command spelling run from the root.
            for match in DOT_PATH.finditer(line):
                if not _within(match.span(), spans):
                    faults += unresolved(match.group(), _reference("", match.group(1)))
            for match in RELATIVE_PATH.finditer(line):
                if not _within(match.span(1), spans):
                    faults += unresolved(match.group(1), _reference(base, match.group(1)))
        if markdown:
            for match in INLINE_PATH.finditer(line):
                inline = match.group(1)
                # `REPOSITORY_PATH`, `DOT_PATH` and `RELATIVE_PATH` own their spellings.
                if (
                    REPOSITORY_PATH.fullmatch(inline)
                    or DOT_PATH.fullmatch(inline)
                    or RELATIVE_PATH.fullmatch(inline)
                    or TEMPLATE.search(inline)
                    or _within(match.span(1), spans)
                ):
                    continue
                if not _resolves(inline, base, known):
                    faults += unresolved(inline, _reference(base, inline))
            for match in MARKDOWN_LINK.finditer(line):
                if _within(match.span(1), historical):
                    continue
                link = match.group(1)
                if not TEMPLATE.search(link):
                    faults += unresolved(link, _reference("" if link.startswith("/") else base, link))
    # Extractors that read one spelling yield the same resolved path.
    return list(dict.fromkeys(faults))


def data_faults(
    path: str,
    text: str,
    known: set[str],
    is_ignored=lambda target: False,
    written: frozenset[str] = frozenset(),
    deferred: Counter | None = None,
) -> list[str]:
    """Path-named members of a structured data file that resolve nowhere.

    Its reader may resolve a value from the repository root or from the file's
    directory, so either reading resolves it, and so does a reading git
    ignores. The fault names the file-relative reading of a `../` value and
    the root-relative reading of any other, or the value as written when a
    `..` climbs above the root in both. `deferred` counts the members whose
    string `CARGO_PATH` extracts (`data_ownership`); they are left to it.
    """
    try:
        members = list(_data_members(path, text))
    except (ValueError, tomllib.TOMLDecodeError):
        return [f"{path}:0: unparseable {Path(path).suffix[1:]}"]
    base = str(Path(path).parent)
    lines = text.splitlines()
    faults = []
    files = bool(DATA_PROSE.match(path))
    deferred = Counter(data_ownership(path, text)[1] if deferred is None else deferred)
    for number, member, value in members:
        if deferred[member, value]:
            deferred[member, value] -= 1
            continue
        if not _data_path(member, value):
            for name in evidence_faults(value, "", known, written, base=base, files=files):
                line = number or next((i for i, text in enumerate(lines, 1) if name in text), 0)
                faults.append(f"{path}:{line}: {name}")
            continue
        readings = [_reference("", value), _reference(base, value)]
        if value.startswith("../"):
            readings.reverse()
        readings = [reading for reading in readings if reading is not None]
        if any(reading in known or is_ignored(reading) for reading in readings):
            continue
        if number is None:
            number = next((i for i, line in enumerate(lines, 1) if value in line), 0)
        faults.append(f"{path}:{number}: {readings[0] if readings else value}")
    return faults


def _cargo_paths(line: str) -> list[tuple[tuple[int, int], str]]:
    """The span and value of each `CARGO_PATH` path on `line`."""
    return [
        (match.span(group), match.group(group))
        for match in CARGO_PATH.finditer(line)
        for group in (1, 2)
        if match.group(group) is not None
    ]


def _data_path(member: str, value: str) -> bool:
    """Whether `data_faults` resolves the value of `member` as a path."""
    return bool(
        DATA_PATH_MEMBER.search(member)
        and "/" in value
        and DATA_PATH_VALUE.fullmatch(value)
        and not TEMPLATE.search(value)
    )


def _within(span: tuple[int, int], spans) -> bool:
    return any(begin <= span[0] and span[1] <= end for begin, end in spans)


def data_ownership(path: str, text: str) -> tuple[dict[int, list[tuple[int, int]]], Counter]:
    """The spans a data file's values own, and the members `CARGO_PATH` extracts.

    Returns the spans by line of the strings `data_faults` resolves as paths,
    and the count of each `(member, value)` whose string is a `CARGO_PATH`
    path. A string counts only when the parsed file holds its member and value.
    """
    try:
        parsed = {(member, value) for _, member, value in _data_members(path, text)}
    except (ValueError, tomllib.TOMLDecodeError):
        return {}, Counter()
    lines = text.splitlines()
    owned: dict[int, list[tuple[int, int]]] = {}
    deferred: Counter = Counter()
    for number, span, member, value in _literals(path, text):
        if (member, value) not in parsed:
            continue
        if path.endswith("Cargo.toml") and (span, value) in _cargo_paths(lines[number - 1]):
            deferred[member, value] += 1
        elif _data_path(member, value):
            owned.setdefault(number, []).append(span)
    return owned, deferred


def _literals(path: str, text: str):
    """Yields `(line, span, member, value)` of each one-line string of a data file.

    `member` is the name `_data_members` gives the string's value.
    """
    if path.endswith((".yaml", ".yml")):
        owner = None
        for number, line in enumerate(text.splitlines(), 1):
            if member := YAML_MEMBER.match(line):
                owner = member.group(1) if not member.group(3) else None
                yield number, member.span(3), member.group(1), member.group(3)
            elif (item := YAML_ITEM.match(line)) and owner is not None:
                yield number, item.span(2), owner, item.group(2)
        return
    starts = [0]
    for line in text.splitlines(keepends=True):
        starts.append(starts[-1] + len(line))
    scanned = _json_strings(text) if path.endswith(".json") else _toml_strings(text)
    number = 0
    for start, end, member, value in scanned:
        while number + 1 < len(starts) and starts[number + 1] <= start:
            number += 1
        yield number + 1, (start - starts[number], end - starts[number]), member, value


def _decoded(token: str) -> str:
    if token.startswith("'"):
        return token[1:-1]
    try:
        return json.loads(token)
    except ValueError:
        return token[1:-1]


def _json_strings(text: str):
    """`(start, end, member, value)` of each JSON string value, in text order."""
    tokens = list(JSON_TOKEN.finditer(text))
    # A frame is an object with its current key, or an array with its name.
    frames: list[list] = []
    for index, token in enumerate(tokens):
        kind = token.group()
        if kind == "{":
            frames.append(["{", None])
        elif kind == "[":
            frames.append(["[", frames[-1][1] if frames else None])
        elif kind in ("}", "]"):
            if frames:
                frames.pop()
        elif kind != ":" and frames:
            if index + 1 < len(tokens) and tokens[index + 1].group() == ":":
                frames[-1][1] = _decoded(kind)
            elif frames[-1][1] is not None:
                yield token.start() + 1, token.end() - 1, frames[-1][1], _decoded(kind)


def _toml_strings(text: str):
    """`(start, end, member, value)` of each one-line TOML string value, in text order."""
    frames: list[list] = [["{", None]]
    key, header, parts = True, False, []
    for token in TOML_TOKEN.finditer(text):
        kind = token.group()
        if kind.startswith("#"):
            continue
        if kind == "\n":
            if len(frames) == 1:
                key, header, parts = True, False, []
            continue
        if header:
            continue
        string = kind[0] in "\"'"
        if key:
            if kind == "[" and len(frames) == 1 and not parts:
                header = True
            elif kind == "=":
                frames[-1][1] = parts[-1] if parts else None
                key, parts = False, []
            elif kind == "}":
                frames.pop()
                key = False
            elif kind not in (".", ","):
                parts.append(_decoded(kind) if string else kind)
        elif kind == "[":
            frames.append(["[", frames[-1][1]])
        elif kind == "{":
            frames.append(["{", None])
            key = True
        elif kind in ("]", "}") and len(frames) > 1:
            frames.pop()
        elif kind == ",":
            key = frames[-1][0] == "{"
        elif string and kind[:3] not in ('"""', "'''") and frames[-1][1] is not None:
            yield token.start() + 1, token.end() - 1, frames[-1][1], _decoded(kind)


def _data_members(path: str, text: str):
    """Yields `(line or None, member name, string value)` of a data file."""
    if path.endswith((".yaml", ".yml")):
        # Line-wise: a `name: value` member, or a list item under `name:`.
        owner = None
        for number, line in enumerate(text.splitlines(), 1):
            if member := YAML_MEMBER.match(line):
                owner = member.group(1) if not member.group(3) else None
                yield number, member.group(1), member.group(3)
            elif (item := YAML_ITEM.match(line)) and owner is not None:
                yield number, owner, item.group(2)
        return
    document = json.loads(text) if path.endswith(".json") else tomllib.loads(text)
    stack = [(None, document)]
    while stack:
        name, value = stack.pop()
        if isinstance(value, dict):
            stack.extend(reversed([(str(key), member) for key, member in value.items()]))
        elif isinstance(value, list):
            stack.extend(reversed([(name, member) for member in value]))
        elif isinstance(value, str) and name is not None:
            yield None, name, value


def issue_faults(
    path: str,
    text: str,
    known: set[str],
    written: frozenset[str] = frozenset(),
    invariants: frozenset[str] | None = None,
    history: bool = False,
    trees: Trees | None = None,
) -> list[str]:
    """An issue's references resolve from the repository root; its links must exist.

    A link is a document entry's `path` and the `resolved_path` of each of its
    non-external assets; git-ignored build output such as `target/doc` passes.
    With `trees`, a repository link pinned to a commit resolves in that commit's
    tree; other links and unqualified prose paths resolve only in the checkout.
    A tracker path resolves only against the store.

    `history` skips the evidence-name and invariant checks of its prose.
    """
    issue = json.loads(text)
    prose = "\n".join(filter(None, [issue.get("description"), issue.get("context") if isinstance(issue.get("context"), str) else None]))
    faults = faults_in(
        path, prose, known, base="", evidence=not history, written=written, invariants=invariants,
        trees=trees,
    )

    def resolves(target: str | None, commit: str | None, pinned: bool = False) -> bool:
        if target is None:
            return False
        if _tracker(target) or trees is None:
            return target in known
        if pinned and commit:
            return trees.holds([commit], target)
        return target in known

    for document in issue.get("documents", []):
        target = _reference("", document["path"])
        if not resolves(target, document.get("commit"), pinned=True):
            faults.append(f"{path}:0: {document['path'] if target is None else target}")
    # Every local link a document entry carries: its scanned assets, local,
    # directory or missing; an external asset is a URL.
    faults += [
        f"{path}:0: {spelling if target is None else target}"
        for document in issue.get("documents", [])
        for asset in document.get("assets", [])
        if asset.get("asset_type") != "external"
        and (spelling := str(asset.get("resolved_path", "")).rstrip("/"))
        and not TEMPLATE.search(spelling)
        and not resolves(target := _reference("", spelling), None)
        and not resolves(target, document.get("commit"), pinned=True)
    ]
    return faults


class Trees:
    """Path lookups in commit trees of the git objects every checkout shares."""

    def __init__(self, root: Path):
        self.root = root
        self.commits: dict[str, tuple[str | None, str | None]] = {}
        self.removal_parents: dict[str, str] = {}

    def prose_fault(self, revision: str, target: str) -> str | None:
        """The reason a hexadecimal commit-qualified prose path does not resolve."""
        if revision not in self.commits:
            # Object prefixes bypass local refs with hexadecimal names.
            commits = [
                candidate
                for candidate in git(self.root, "rev-parse", f"--disambiguate={revision.lower()}").split()
                if git(self.root, "cat-file", "-t", candidate).strip() == "commit"
            ]
            if len(commits) != 1:
                reason = ("ambiguous abbreviated commit" if len(commits) > 1
                          else "commit does not hold the path")
                self.commits[revision] = (None, reason)
            else:
                commit = commits[0]
                ancestor = subprocess.run(
                    ["git", "-C", str(self.root), "merge-base", "--is-ancestor", commit, "HEAD"],
                    capture_output=True,
                )
                if ancestor.returncode not in (0, 1):
                    ancestor.check_returncode()
                self.commits[revision] = (
                    commit, None if ancestor.returncode == 0 else "commit not an ancestor of HEAD"
                )
        commit, reason = self.commits[revision]
        if reason:
            return reason
        return None if self.holds([commit], target) else "commit does not hold the path"

    def removal_parent(self, target: str) -> str:
        """The short SHA of the parent of the last deletion of `target` in HEAD's history."""
        if target not in self.removal_parents:
            parents = git(
                self.root, "log", "HEAD", "--no-renames", "--diff-filter=D", "-1",
                "--format=%P", "--", target,
            ).split()
            self.removal_parents[target] = git(self.root, "rev-parse", "--short", parents[0]).strip()
        return self.removal_parents[target]

    def holds(self, revisions: list[str], target: str) -> bool:
        """Whether any of `revisions` holds the normalized repository path `target`."""
        if not revisions or target == ".":
            return False
        lines = subprocess.run(
            ["git", "-C", str(self.root), "cat-file", "--batch-check"],
            input="".join(f"{revision}:{target}\n" for revision in revisions),
            check=True, capture_output=True, text=True,
        ).stdout.splitlines()
        # A present object prints its size last; a missing one `missing`.
        return any(line.rsplit(" ", 1)[-1].isdigit() for line in lines)


def _evidence_kind(name: str) -> bool:
    return bool(EVIDENCE_NAME.search(name) or INLINE_EVIDENCE_NAME.search(name))


def _resolves(name: str, base: str, known: set[str]) -> bool:
    """Whether a file name of prose resolves.

    A `./` name resolves from `base` or the root. Another name with
    directories resolves from `base` or a directory enclosing it, as a crate's
    `src/lib.rs` or a skill's `references/x.md` does. Bare names use those
    same directories; issue prose uses only the root.
    """
    parts = base.split("/") if base else []
    depths = (len(parts), 0) if name.startswith("./") else range(len(parts), -1, -1)
    return any(
        (target := _reference("/".join(parts[:depth]), name)) is not None and target in known
        for depth in depths
    )


def _literal_names(value: str) -> set[str]:
    file = LITERAL_FILE.search(value)
    return {file['name']} if file else set()


def _python_written(text: str, helpers: dict[str, int]) -> set[str]:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return set()
    names = set()

    def expression(node, bindings):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return _literal_names(node.value)
        if isinstance(node, ast.Name):
            return bindings.get(node.id, set())
        if isinstance(node, ast.JoinedStr):
            return expression(node.values[-1], bindings) if node.values else set()
        if isinstance(node, ast.BinOp):
            return expression(node.right, bindings)
        if isinstance(node, ast.Call):
            # Only path constructors and joins, never arbitrary helpers.
            if isinstance(node.func, ast.Name) and node.func.id in {'Path', 'str'}:
                return expression(node.args[-1], bindings) if node.args else set()
            if isinstance(node.func, ast.Attribute) and node.func.attr in {'join', 'joinpath'}:
                return expression(node.args[-1], bindings) if node.args else set()
        return set()

    constants = {}
    for node in tree.body:
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            for target in targets:
                if isinstance(target, ast.Name) and target.id.isupper():
                    constants[target.id] = expression(node.value, constants)

    class Writes(ast.NodeVisitor):
        def __init__(self):
            self.bindings = dict(constants)

        def visit_FunctionDef(self, node):
            visitor = Writes()
            for statement in node.body:
                visitor.visit(statement)

        visit_AsyncFunctionDef = visit_FunctionDef

        def visit_Assign(self, node):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    self.bindings[target.id] = expression(node.value, self.bindings)
            self.generic_visit(node)

        def visit_AnnAssign(self, node):
            if isinstance(node.target, ast.Name):
                self.bindings[node.target.id] = expression(node.value, self.bindings)
            self.generic_visit(node)

        def visit_Call(self, node):
            function = node.func
            name = function.id if isinstance(function, ast.Name) else (
                function.attr if isinstance(function, ast.Attribute) else ''
            )
            if name in helpers and len(node.args) > helpers[name]:
                names.update(expression(node.args[helpers[name]], self.bindings))
            opened = isinstance(function, ast.Name) and function.id == 'open'
            method = function.attr if isinstance(function, ast.Attribute) else ''
            if opened or method == 'open':
                offset = 1 if opened else 0
                mode = next((kw.value for kw in node.keywords if kw.arg == 'mode'),
                            node.args[offset] if len(node.args) > offset else None)
                if isinstance(mode, ast.Constant) and isinstance(mode.value, str) and any(
                    flag in mode.value for flag in 'wax+'
                ):
                    if opened and node.args:
                        names.update(expression(node.args[0], self.bindings))
                    elif not opened:
                        names.update(expression(function.value, self.bindings))
            elif method in {'write_text', 'write_bytes', 'touch'}:
                names.update(expression(function.value, self.bindings))
            self.generic_visit(node)

    Writes().visit(tree)
    return names


# Tokenize strings and comments before looking for balanced calls and functions.
SOURCE_TOKEN = re.compile(
    r'//[^\n]*|/\*.*?\*/|r(?P<hashes>\#*)".*?"(?P=hashes)|"(?:[^"\\]|\\.)*"'
    r"|'(?:[^'\\\n]|\\.)'|[A-Za-z_]\w*|::|[^\s]", re.DOTALL
)


def _matching(tokens, start):
    pairs = {'(': ')', '[': ']', '{': '}'}
    stack = []
    for index in range(start, len(tokens)):
        token = tokens[index]
        if token in pairs:
            stack.append(pairs[token])
        elif stack and token == stack[-1]:
            stack.pop()
            if not stack:
                return index
    return len(tokens) - 1


def _native_scopes(tokens):
    """Function bodies, with nested functions removed from their parent scope."""
    scopes = []
    outside = []
    i = 0
    while i < len(tokens):
        # Rust fn, or a C-style function declarator followed by a body.
        start = i if tokens[i] == 'fn' else None
        if (tokens[i] == '(' and i and re.fullmatch(r'\w+', tokens[i - 1])
                and tokens[i - 1] not in {'if', 'for', 'while', 'switch', 'catch'}):
            closing = _matching(tokens, i)
            if closing + 1 < len(tokens) and tokens[closing + 1] == '{':
                start = i
        if start is not None:
            opening = next((j for j in range(i, len(tokens)) if tokens[j] in {'{', ';'}), None)
            if opening is not None and tokens[opening] == '{':
                end = _matching(tokens, opening)
                scopes.extend(_native_scopes(tokens[opening + 1:end]))
                i = end + 1
                continue
        outside.append(tokens[i])
        i += 1
    return scopes + [outside]


def _native_constants(tokens):
    constants = {}
    for i, token in enumerate(tokens):
        if token != 'const' or i + 1 == len(tokens):
            continue
        end = next((j for j in range(i, len(tokens)) if tokens[j] == ';'), len(tokens))
        if '=' not in tokens[i:end]:
            continue
        value = tokens[tokens.index('=', i, end) + 1:end]
        if len(value) == 1 and re.fullmatch(r'r?\#*".*"\#*', value[0], re.DOTALL):
            constants[tokens[i + 1]] = _literal_names(re.sub(r'^r?\#*"|"\#*$', '', value[0]))
    return constants


def _native_written(
    text: str, constants: dict[str, set[str]], helpers: dict[str, int]
) -> set[str]:
    tokens = [m[0] for m in SOURCE_TOKEN.finditer(text) if not m[0].startswith(('//', '/*'))]
    names = set()

    def expression(parts, bindings):
        found = set()
        i = 0
        while i < len(parts):
            part = parts[i]
            if part == '(' and i:
                callee = parts[i - 1]
                if callee == '!' and i > 1:
                    callee = parts[i - 2]
                if re.fullmatch(r'\w+', callee) and callee not in {
                    'join', 'from', 'new', 'format', 'to_path_buf', 'as_path', 'clone',
                }:
                    i = _matching(parts, i) + 1
                    continue
            if part.startswith(('"', 'r"', 'r#"')):
                value = re.sub(r'^r?\#*"|"\#*$', '', part)
                found.update(_literal_names(value))
            elif part in bindings:
                found.update(bindings[part])
            i += 1
        return found

    scopes = _native_scopes(tokens)
    constants = {**constants, **_native_constants(scopes[-1])}
    for scope in scopes:
        bindings = {**constants, **_native_constants(scope)}
        for i, token in enumerate(scope):
            if token == '=' and i and re.fullmatch(r'\w+', scope[i - 1]):
                end = next((j for j in range(i, len(scope)) if scope[j] == ';'), len(scope))
                bindings[scope[i - 1]] = expression(scope[i + 1:end], bindings)
            if token != '(' or not i:
                continue
            end = _matching(scope, i)
            # The first argument ends at its first top-level comma.
            arg_end = i + 1
            while arg_end < end:
                if scope[arg_end] == ',':
                    break
                arg_end = (_matching(scope, arg_end) + 1
                           if scope[arg_end] in {'(', '[', '{'} else arg_end + 1)
            callee = ''.join(scope[max(0, i - 4):i])
            receiver = ''
            if scope[i - 1] == 'open':
                statement = next((j + 1 for j in range(i - 1, -1, -1) if scope[j] == ';'), 0)
                receiver = ''.join(scope[statement:i])
            write_open = (
                receiver.endswith('.open')
                and re.search(r'(?:OpenOptions::new|File::options)\(\)', receiver)
                and re.search(r'\.(?:write|append|create|create_new|truncate)\(true\)', receiver)
            )
            if (re.search(r'(?<!\w)(?:File::create|fs::write|fopen)$', callee)
                    or write_open or scope[i - 1] in helpers):
                if not callee.endswith('fopen') or any(
                    re.fullmatch(r'"(?:[wax][^"\n]*|r[^"\n]*\+[^"\n]*)"', part)
                    for part in scope[arg_end + 1:end]
                ):
                    argument = i + 1
                    for _ in range(helpers.get(scope[i - 1], 0)):
                        argument = arg_end + 1
                        arg_end = argument
                        while arg_end < end and scope[arg_end] != ',':
                            arg_end = (_matching(scope, arg_end) + 1
                                       if scope[arg_end] in {'(', '[', '{'} else arg_end + 1)
                    names.update(expression(scope[argument:arg_end], bindings))
    return names


def _shell_written(text: str) -> set[str]:
    names = set()
    bindings = {}
    parents = []
    for line in text.splitlines():
        if re.match(r'\s*(?:function\s+\w+(?:\(\))?|\w+\s*\(\s*\))\s*\{', line):
            parents.append(bindings)
            bindings = {key: value for key, value in bindings.items() if key.isupper()}
        try:
            lexer = shlex.shlex(line, posix=True, punctuation_chars='><|;&')
            lexer.whitespace_split = True
            tokens = list(lexer)
        except ValueError:
            continue
        for token in tokens:
            if match := re.fullmatch(r'(\w+)=(.*)', token):
                bindings[match[1]] = _literal_names(match[2])
        for i, token in enumerate(tokens[:-1]):
            if token not in {'>', '>>', '-o', 'tee'}:
                continue
            if token == 'tee' and i and tokens[i - 1] not in {'|', ';', '&&', '||'}:
                continue
            output = i + 1
            while token == 'tee' and output < len(tokens) and tokens[output].startswith('-'):
                output += 1
            if output == len(tokens):
                continue
            value = tokens[output]
            names.update(_literal_names(value))
            variable = re.fullmatch(r'\$\{?(\w+)\}?', value)
            if variable:
                names.update(bindings.get(variable[1], set()))
        if parents and re.search(r'(?:^|;)\s*}\s*;?\s*$', line):
            bindings = parents.pop()
    return names


def writer_helper_faults(texts: dict[str, str], helpers: dict[str, int]) -> list[str]:
    """Configured helpers must still have a tracked function definition."""
    defined = set()
    for path, text in texts.items():
        if path.endswith('.py'):
            try:
                tree = ast.parse(text)
            except SyntaxError:
                continue
            defined.update(node.name for node in ast.walk(tree)
                           if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)))
        elif path.endswith('.sh'):
            defined.update(re.findall(
                r'^\s*(?:function\s+)?(\w+)\s*\(\s*\)\s*\{', text, re.MULTILINE
            ))
        elif path.endswith(WRITER_SUFFIXES):
            tokens = [m[0] for m in SOURCE_TOKEN.finditer(text)
                      if not m[0].startswith(('//', '/*'))]
            for i, token in enumerate(tokens):
                if token == 'fn' and i + 1 < len(tokens):
                    body = next((part for part in tokens[i + 2:] if part in {'{', ';'}), None)
                    if body == '{':
                        defined.add(tokens[i + 1])
                elif (path.endswith(('.c', '.cpp', '.h', '.hip')) and token == '('
                      and i and re.fullmatch(r'\w+', tokens[i - 1])):
                    end = _matching(tokens, i)
                    if end + 1 < len(tokens) and tokens[end + 1] == '{':
                        defined.add(tokens[i - 1])
    return [f'{EXCEPTIONS}:1: writer helper {name} has no function definition'
            for name in sorted(helpers.keys() - defined)]


def written_names(
    texts: dict[str, str], helpers: dict[str, int] | None = None
) -> frozenset[str]:
    """Names reaching a syntactic write in one function or script.

    Only named constants enter function scopes. Python uses its AST;
    native sources use balanced tokens; shell scripts use redirects, tee and
    -o. Listed writer helpers count as writes of their configured path argument.
    """
    helpers = helpers or {}
    names = set()
    candidates: dict[str, set[str]] = {}
    for path, text in texts.items():
        if path.endswith(WRITER_SUFFIXES) and not path.endswith(('.py', '.sh')):
            tokens = [m[0] for m in SOURCE_TOKEN.finditer(text) if not m[0].startswith(('//', '/*'))]
            for name, values in _native_constants(_native_scopes(tokens)[-1]).items():
                candidates.setdefault(name, set()).update(values)
    constants = {name: values for name, values in candidates.items() if len(values) == 1}
    for path, text in texts.items():
        if path.endswith('.py'):
            names.update(_python_written(text, helpers))
        elif path.endswith('.sh'):
            names.update(_shell_written(text))
        elif path.endswith(WRITER_SUFFIXES):
            names.update(_native_written(text, constants, helpers))
    return frozenset(names)


def _reference(base: str, spelling: str) -> str | None:
    """The normalized repository path `spelling` names from the directory `base`.

    `base` is a repository path, empty for the root. None when a `..` climbs
    above the root: such a reference resolves nowhere.
    """
    parts: list[str] = []
    for part in f"{base}/{spelling}".split("/"):
        if part == "..":
            if not parts:
                return None
            parts.pop()
        elif part not in ("", "."):
            parts.append(part)
    return "/".join(parts) or "."


def _trimmed(spelling: str) -> str:
    """`spelling` without trailing sentence punctuation, keeping a final `..`."""
    while spelling[-1:] in (".", ",", ":", ";") and not (
        spelling == ".." or spelling.endswith("/..")
    ):
        spelling = spelling[:-1]
    return spelling


def _canonical(target: str) -> bool:
    """Whether a fault's target is a resolved path rather than an unresolved spelling."""
    return _reference("", target) == target


def _named(token: str, base: str) -> str | None:
    """The path a file name of prose names.

    A spelling `REPOSITORY_PATH` or `DOT_PATH` reads resolves from the root,
    another with directories from `base`; a bare name has no location.
    """
    if REPOSITORY_PATH.fullmatch(token) or DOT_PATH.fullmatch(token):
        return _reference("", token)
    return _reference(base, token) if "/" in token else token


def excepted(
    root: Path, fault: str, exceptions: list[dict[str, str]], removed: frozenset[str] = frozenset(),
    *, text: str | None = None,
) -> bool:
    """An entry exempts its files; with `planned`, only paths of files to come.

    `removed` holds paths deleted in checkout history and their directories; such a
    path is not to come. A `history` entry exempts no fault (`history`).
    """
    location, target = fault.rsplit(": ", 1)
    path = location.rsplit(":", 1)[0]
    for entry in exceptions:
        if "history" in entry:
            continue
        if _matches(path, entry):
            planned = entry.get("planned")
            if planned is None:
                return True
            if (
                not target.startswith(HOST_LOCAL_FAULT)
                and _canonical(target)
                and target.startswith(tuple(planned))
                and target.rstrip("/") not in removed
                and _open_issue(root, path, text)
            ):
                return True
    return False


def _matches(path: str, entry: dict) -> bool:
    """`path` matches the entry's glob, or one of its list of globs."""
    globs = entry["path"]
    return any(fnmatch.fnmatch(path, glob) for glob in ([globs] if isinstance(globs, str) else globs))


def removed_paths(root: Path) -> frozenset[str]:
    """Paths checkout history deleted or moved away, with their directories."""
    deleted = git(root, "log", "HEAD", "--no-renames", "--diff-filter=D", "--name-only", "--format=").split("\n")
    return frozenset(resolvable_set([path for path in deleted if path]))


def invariant_ids(root: Path) -> frozenset[str]:
    """Identifiers of the invariant projection between the `jit:invariants` markers."""
    file = root / INVARIANT_PROJECTION
    text = file.read_text() if file.is_file() else ""
    return frozenset(name for block in PROJECTION.findall(text) for name in PROJECTED_ID.findall(block))


def data_root(root: Path, environ=os.environ) -> Path:
    """`JIT_DATA_DIR` when set, otherwise `.jit` under the checkout; refuses one in a linked worktree."""
    value = environ.get("JIT_DATA_DIR")
    if value:
        return Path(value).absolute()
    local = root / STORE
    if not linked_worktree(root):
        return local
    if local.exists():
        raise SystemExit(
            "check-references: the linked worktree holds a .jit of its own, a stale or "
            "worktree-local store; remove it or run "
            "`scripts/tracker-env python3 scripts/check-references.py --scope repository`"
        )
    return local


def linked_worktree(root: Path) -> bool:
    """Whether `root` is a linked worktree: its git directory is not the common one."""
    try:
        own, common = git(root, "rev-parse", "--git-dir", "--git-common-dir").splitlines()
    except subprocess.CalledProcessError:
        return False
    return (root / own).resolve() != (root / common).resolve()


def _tracker(target: str) -> bool:
    """Whether a normalized repository path belongs to the store."""
    return target == STORE or target.startswith(STORE + "/")


class Store:
    """The files of the store at a data root and its repository's ignore rules.

    Its files are the tracked and the untracked unignored files, under the data
    root, of the git repository that contains it; outside any repository, every
    file under the data root.
    """

    def __init__(self, data: Path):
        self.mounted = (data / STORE_INDEX).is_file()
        self.top: Path | None = None
        self.prefix = ""
        self.files: list[str] = []
        if not self.mounted:
            return
        try:
            self.top = Path(git(data, "rev-parse", "--show-toplevel").removesuffix("\n"))
        except subprocess.CalledProcessError:
            self.files = sorted(str(p.relative_to(data)) for p in data.rglob("*") if p.is_file())
            return
        prefix = os.path.relpath(data.resolve(), self.top.resolve())
        self.prefix = "" if prefix == "." else prefix + "/"
        listed = git(
            self.top, "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", prefix
        ).split("\0")[:-1]
        self.files = [p[len(self.prefix):] for p in dict.fromkeys(listed) if p.startswith(self.prefix)]

    def ignored(self, target: str) -> bool:
        """Whether the store's repository ignores the tracker reference `target`."""
        return self.top is not None and target != STORE and ignored(
            self.top, self.prefix + target[len(STORE) + 1:]
        )


class Unchecked(set):
    """Known paths with every tracker reference passing; `tracker` records them."""

    def __init__(self, known: set[str]):
        super().__init__(known)
        self.tracker: set[str] = set()

    def __contains__(self, target) -> bool:
        if isinstance(target, str) and _tracker(target):
            self.tracker.add(target)
            return True
        return super().__contains__(target)


def history(root: Path, path: str, exceptions: list[dict[str, str]], text: str | None = None) -> bool:
    """Whether an entry with `history = "closed"` marks the issue at `path` as history.

    A closed issue's prose then may name evidence and invariants the
    repository no longer holds; its repository paths and links still resolve.
    """
    return any(
        entry.get("history") == "closed" and _matches(path, entry)
        for entry in exceptions
    ) and not _open_issue(root, path, text)


def _open_issue(root: Path, path: str, text: str | None = None) -> bool:
    return json.loads((root / path).read_text() if text is None else text).get("state") in OPEN_STATES


def ignored(root: Path, target: str) -> bool:
    """Whether git ignores `target`, as it would with every directory link a directory.

    Git refuses a path beyond a symbolic link, so a path through one is asked of a
    tree mirroring each component by its lstat type, a directory link as a directory,
    with the regular ignore files on the way and `root`'s git directory and excludes file.
    """
    parts = Path(target).parts
    if not any((root / Path(*parts[:end])).is_symlink() for end in range(1, len(parts) + 1)):
        return _check_ignore(["-C", str(root)], target)
    with tempfile.TemporaryDirectory() as tree:
        for end in range(len(parts) + 1):
            source, mirror = root / Path(*parts[:end]), Path(tree, *parts[:end])
            if source.is_symlink() and not source.is_dir():
                mirror.symlink_to(os.readlink(source))
                break
            if source.is_file():
                mirror.touch()
                break
            if not source.is_dir():
                break
            mirror.mkdir(exist_ok=True)
            # Git reads only a regular ignore file.
            rules = source / ".gitignore"
            if rules.is_file() and not rules.is_symlink():
                (mirror / ".gitignore").write_bytes(rules.read_bytes())
        git_dir = git(root, "rev-parse", "--absolute-git-dir").strip()
        excludes = subprocess.run(
            ["git", "-C", str(root), "config", "--path", "core.excludesFile"],
            capture_output=True, text=True,
        ).stdout.strip()
        context = [f"--git-dir={git_dir}", f"--work-tree={tree}", "-C", tree]
        if excludes:
            context += ["-c", f"core.excludesFile={root / excludes}"]
        return _check_ignore(context, target)


def _check_ignore(context: list[str], target: str) -> bool:
    # A directory rule matches only with the trailing slash.
    return any(
        subprocess.run(
            ["git", *context, "check-ignore", "-q", "--no-index", candidate],
            capture_output=True,
        ).returncode
        == 0
        for candidate in (target, target + "/")
    )


def _qualified_prose(path: str) -> bool:
    """Whether `path` is store prose that may name `<commit>:<path>`."""
    return fnmatch.fnmatch(path, ".jit/issues/*.json") or (_tracker(path) and path.endswith(".md"))


def scan(
    path: str,
    text: str,
    known: set[str],
    is_ignored=lambda target: False,
    written: frozenset[str] = frozenset(),
    invariants: frozenset[str] | None = None,
    is_history: bool = False,
    trees: Trees | None = None,
) -> list[str]:
    if fnmatch.fnmatch(path, ".jit/issues/*.json"):
        return issue_faults(path, text, known, written, invariants, is_history, trees)
    owned, deferred = data_ownership(path, text) if path.endswith(DATA_SUFFIXES) else ({}, Counter())
    faults = faults_in(
        path, text, known, written=written, invariants=invariants, owned=owned,
        trees=trees if _qualified_prose(path) else None,
    )
    if path.endswith(DATA_SUFFIXES):
        faults += [
            fault
            for fault in data_faults(path, text, known, is_ignored, written, deferred)
            if fault not in faults
        ]
    return faults


def check(
    root: Path, data: Path | None = None, notes: list[str] | None = None, *, scope: str | None = None,
) -> list[str]:
    """Faults in `scope` of the checkout at `root` with the store at `data`.

    `notes` receives the counts of what the checker left unchecked. The
    self-test uses `None` to compare scoped results with the full scan.
    """
    data = data_root(root) if data is None else data
    notes = [] if notes is None else notes
    store = Store(data)
    if scope == "tracker" and not store.mounted:
        raise SystemExit(f"check-references: no tracker store at {data} (missing {STORE_INDEX})")
    tracked = git(root, "ls-files", "-z").split("\0")[:-1]
    files = {path: root / path for path in tracked}
    if store.mounted:
        known = resolvable_set([p for p in tracked if not _tracker(p)] + [f"{STORE}/{p}" for p in store.files])
        known.add(STORE)
    else:
        known = Unchecked(resolvable_set(tracked))
    # `_reference` names the repository root `.`.
    known.add(".")
    if store.mounted:
        files = {path: file for path, file in files.items() if not _tracker(path)}
        files.update({f"{STORE}/{path}": data / path for path in store.files})
    config = root / EXCEPTIONS
    configuration = tomllib.loads(config.read_text()) if config.exists() else {}
    exceptions = configuration.get('exception', [])
    helpers = configuration.get('writer_helpers', {})

    def in_scope(path: str) -> bool:
        return scope is None or scope == ("tracker" if _tracker(path) else "repository")

    texts = {}
    for path, file in files.items():
        # Sources in either tree can establish that an evidence name is written.
        if not in_scope(path) and not path.endswith(WRITER_SUFFIXES):
            continue
        if file.is_symlink() or not file.is_file():
            continue
        if file.stat().st_size > MAX_TEXT_BYTES:
            continue
        try:
            texts[path] = file.read_text()
        except UnicodeDecodeError:
            continue
    written = written_names(texts, helpers)
    invariants = invariant_ids(root)
    removed = removed_paths(root)
    trees = Trees(root)
    faults = writer_helper_faults(texts, helpers) if in_scope(EXCEPTIONS) else []

    def is_ignored(target: str) -> bool:
        # The code repository's rules never excuse a tracker reference, and
        # no rule excuses a spelling that resolves nowhere.
        if not _canonical(target):
            return False
        return store.ignored(target) if _tracker(target) else ignored(root, target)
    for path, text in texts.items():
        if not in_scope(path):
            continue
        found = scan(
            path,
            text,
            known,
            is_ignored,
            written,
            invariants,
            fnmatch.fnmatch(path, ".jit/issues/*.json") and history(root, path, exceptions, text),
            trees,
        )
        # A bare evidence name has no location, so git's ignore rules do not
        # excuse it; any other bare name git ignores is run output.
        accepted = [
            fault for fault in dict.fromkeys(found)
            if not excepted(root, fault, exceptions, removed, text=text)
            and not (
                not (target := fault.rsplit(": ", 1)[1]).startswith(("@/", HOST_LOCAL_FAULT))
                and ("/" in target or not _evidence_kind(target))
                and is_ignored(target)
            )
        ]
        for fault in accepted:
            location, target = fault.rsplit(": ", 1)
            if (
                _qualified_prose(path)
                and not location.endswith(":0")
                and not target.startswith(HOST_LOCAL_FAULT)
                and not _tracker(target)
                and target in removed
            ):
                fault += (f" — removed in history; write it as "
                          f"`{trees.removal_parent(target)}:{target}`")
            faults.append(fault)
    if not store.mounted:
        notes.append(
            f"check-references: {len(known.tracker)} tracker reference(s) left unchecked: "
            "no store index at the data root"
            + ("; a linked worktree runs it as "
               "`scripts/tracker-env python3 scripts/check-references.py --scope repository`"
               if linked_worktree(root) else "")
        )
    return faults


def self_test() -> None:
    historical_self_test()
    helpers = {'publish_atomic': 0}
    sources = {'src/helpers.rs': (
        'fn publish_atomic(path: &Path) {}\n'
        'fn write(dir: &Path) { let path = dir.join("listed.log"); '
        'publish_atomic(&path); unlisted(dir.join("unlisted.log")); }'
    )}
    assert written_names(sources, helpers) == {'listed.log'}
    assert faults_in('docs/helpers.md', '`listed.log`\n`unlisted.log`', set(),
                     written=written_names(sources, helpers)) == [
        'docs/helpers.md:2: unlisted.log'
    ]
    assert not writer_helper_faults(sources, helpers)
    assert writer_helper_faults(sources, {'missing': 0}) == [
        f'{EXCEPTIONS}:1: writer helper missing has no function definition'
    ]
    assert writer_helper_faults({'src/declaration.rs': 'fn missing(path: &Path);'},
                                {'missing': 0})
    assert written_names({'src/helpers.rs': (
        'fn write(dir: &Path) { write_csv("payload.log", dir.join("second.log")); }'
    )}, {'write_csv': 1}) == {'second.log'}
    assert written_names({'src/helpers.py': (
        'def write(out):\n'
        '    path = out / "python.log"\n'
        '    publish_atomic(path, "payload.log")\n'
        '    unlisted(out / "unlisted.log")\n'
    )}, helpers) == {'python.log'}
    assert written_names({"src/write.py": (
        'OUTPUT = "constant.log"\n'
        'def write(out):\n'
        '    path = out / "assigned.log"\n'
        '    path.write_text("payload.log")\n'
        '    open(out / OUTPUT, "a")\n'
        '    (out / "created.log").touch()\n'
        '    (out / "method.log").open(mode="w")\n'
        'def read(out):\n'
        '    path = out / "other-scope.log"\n'
        '    open(path)\n'
        '    helper(out / "helper.log")\n'
    )}) == {"assigned.log", "constant.log", "created.log", "method.log"}
    assert written_names({"src/write.rs": (
        'const OUTPUT: &str = "constant.log";\n'
        'fn write(out: &Path) {\n'
        'let path = out.join("assigned.log"); File::create(&path);\n'
        'fs::write(out.join(OUTPUT), "payload.log");\n'
        'fs::write(helper("helper.log"), "data");\n'
        '}\n'
        'fn read(out: &Path) { let path = out.join("other-scope.log"); read(path); }\n'
    )}) == {"assigned.log", "constant.log"}
    assert not written_names({"src/nested.rs": (
        'fn outer() { let path = dir.join("nested.log"); '
        'fn inner() { File::create(path); } }'
    )})
    assert written_names({"src/open.rs": (
        'fn f(dir: &Path) { '
        'OpenOptions::new().write(true).open(dir.join("options.log")); '
        'File::open(dir.join("read.log")); }'
    )}) == {"options.log"}
    assert written_names({"write.sh": (
        'OUT="$dir/assigned.log"\n'
        'cat "$dir/read.log" > "$OUT"\n'
        'run | tee "$dir/tee.log"\n'
        'run -o "$dir/output.log"\n'
    )}) == {"assigned.log", "tee.log", "output.log"}
    assert not written_names({"read.sh": (
        'source_path() {\n  path="$dir/other-function.log"\n}\n'
        'write_path() {\n  echo data > "$path"\n}\n'
        'printf \'tee "quoted.log"\'\n'
    )})
    assert "read-only.log" not in written_names({
        "src/read.rs": 'fn load(dir: &Path) { read(dir.join("read-only.log")); }',
    }), "a read-only join must not excuse a citation"
    assert "read-open.log" not in written_names({
        "src/read.py": 'open(out / "read-open.log", "r")',
    }), "a read-mode open must not excuse a citation"
    assert faults_in("docs/page.md", "see /tmp/cache/config.json", set()) == [
        "docs/page.md:1: host-local path /tmp/cache/config.json"
    ], "all cited /tmp paths are host-local"
    for line in ("crates/*/data/tuning-profiles/", "experiments/<name>/data/x.json"):
        assert not any("host-local path" in fault
                       for fault in faults_in("docs/page.md", line, set())), line
    for line in ("/data/run/x.log", "`/mnt/scratch/a`", "see /root/x"):
        assert any("host-local path" in fault
                   for fault in faults_in("docs/page.md", line, set())), line
    assert faults_in("docs/page.md", "see /tmp/source", set())
    assert faults_in("docs/page.md", "run > /tmp/out; see /tmp/input", set())
    for line in ('run > /tmp/out', 'run | tee /tmp/out', 'run -o /tmp/out',
                 'flock -n /tmp/lock run', 'open("/tmp/out", "w")',
                 'Path("/tmp/out").write_text("data")', 'File::create("/tmp/out")'):
        assert not faults_in("docs/page.md", line, set()), line
    assert faults_in("docs/page.md", "see `/tmp`", set())
    assert not faults_in("Containerfile", 'RUN cat /tmp/input', set())
    assert not faults_in(".jit/.gitignore", '/tmp/', set())
    known = resolvable_set(["elsewhere/unique.rs", "docs/local.rs", "root.rs"])
    assert faults_in("docs/page.md", "`unique.rs`", known) == [
        "docs/page.md:1: unique.rs"
    ], "a bare name must not resolve in an unrelated directory"
    assert not faults_in("docs/sub/page.md", "`local.rs` and `root.rs`", known)
    for label in ("unique.rs", "`unique.rs`"):
        assert not faults_in("docs/page.md", f"[{label}](../elsewhere/unique.rs)", known)
    for label in ("different.rs", "`different.rs`"):
        assert faults_in("docs/page.md", f"[{label}](../elsewhere/unique.rs)", known) == [
            "docs/page.md:1: different.rs"
        ]
    assert faults_in("docs/page.md", "[`unique.rs`](../elsewhere/unique.rs) and `unique.rs`", known) == [
        "docs/page.md:1: unique.rs"
    ], "a link resolves only its own label"
    assert faults_in("docs/page.md", "[`gone.rs`](../elsewhere/gone.rs)", known) == [
        "docs/page.md:1: elsewhere/gone.rs"
    ], "a matching label does not excuse an unresolved target"
    assert issue_faults(".jit/issues/test.json", json.dumps({
        "description": "`local.rs`", "state": "ready",
    }), known) == [".jit/issues/test.json:1: local.rs"]
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        git(root, "init", "-q")
        (root / "docs").mkdir()
        (root / "docs/good.md").write_text("[a](bad-link.md) docs/good.md\n")
        (root / "docs/host.md").write_text("see /home/alice/x\n")
        (root / "docs/temp.md").write_text(
            "results in /tmp/bench/run.csv\nscratch at /var/tmp/alice/run.json\n"
            "python3 x.py > /tmp/out.csv\nrun --receipt /tmp/osd/receipt.json\nclone into /tmp/charon\n"
        )
        (root / "docs/gone.md").write_text("see dev/gone/file.json\n")
        (root / "docs/relative.md").write_text("see ../missing/file.txt and ../docs/good.md\n")
        (root / "docs/inline.md").write_text("see `gone/file.json` and `docs/good.md`\n")
        (root / "docs/home.md").write_text("see $HOME/.local/share/x and crates/a/data/b and ../data/c\n")
        (root / "docs/tilde.md").write_text("see ~/vectors/x; ~/.cargo/bin is fine\n")
        (root / "docs/dot-root.md").write_text("see .jit/absent.toml; populate .jit/.\n")
        (root / "docs/listed-a.md").write_text("see dev/listed/a\n")
        (root / "docs/listed-b.md").write_text("see dev/listed/b\n")
        (root / "pkg").mkdir()
        (root / "pkg/Cargo.toml").write_text('a = { path = "../absent-crate" }\nb = { path = "../docs" }\n')
        (root / ".jit/issues").mkdir(parents=True)
        (root / ".jit/issues/a.json").write_text(json.dumps({
            "state": "done",
            "description": "first\ndev/gone/after-newline.md and [x](../issue-link.md) and `gone/issue.md`",
            "documents": [{"path": "dev/gone-document.md"}, {"path": "docs/a.md", "assets": [
                {"asset_type": "local", "resolved_path": "docs/gone-asset.json"},
                {"asset_type": "missing", "resolved_path": "dev/gone-missing.md"},
                {"asset_type": "directory", "resolved_path": "docs/"},
                {"asset_type": "local", "resolved_path": "dev/$template"},
                {"asset_type": "external", "resolved_path": "https://example.invalid/x.pdf"},
            ]}],
        }))
        (root / "docs/dot.md").write_text("run ./scripts/absent.sh\n")
        (root / "docs/rooted.md").write_text("[a](/docs/absent.md) [b](/docs/good.md)\n")
        (root / "src").mkdir()
        (root / "src/lib.rs").write_text('const A: &str = include_str!("../docs/absent.txt");\n')
        (root / ".gitignore").write_text("dev/ignored/\ntarget/\n")
        (root / "data").mkdir()
        (root / "data/fixture.json").write_text(json.dumps({"oracle": {
            "guava_path": "gap-packages/guava-3.21/", "output_dir": "target/oracle",
            "source_file": "docs/good.md", "note": "gap-packages/absent", "log_path": "target/<run>/x",
            "prompt_file": "./docs/good.md", "cacheDir": "absent/camel", "profile": "absent/feature",
        }}, indent=2))
        (root / "data/config.toml").write_text(
            'files = ["../docs/good.md", "absent/listed.txt"]\n[run]\nresults-dir = "dev/gone-results"\n'
        )
        (root / "data/workflow.yml").write_text(
            "steps:\n  - path: missing/cache\n    other: missing/value\n  - path: target/cache\npaths:\n  - 'crates/**'\n  - absent/listed-yaml\n"
        )
        (root / "docs/ignored.md").write_text("see dev/ignored/file\n")
        (root / "logs").mkdir()
        (root / "logs/kept.log").write_text("")
        (root / "docs/evidence.md").write_text(
            "stderr is `f5_wave_resource_usage.log`\n"
            "raw_log: hip/architecture_compile_evidence-v1.log\n"
            "the probe left gap.out and run.stdout behind\n"
            "see make-receipt.py and receipt-inventory.md\n"
            "kept: `kept.log` and logs/kept.log\n"
            "writes `target/run/out.log` and target/gone.log\n"
            "The run writes its receipt under `target/oracle/`:\n"
            "`oracle-receipt.md`, beside `oracle.log`.\n"
            "the tool writes `written.log`; see `{run}/x.log` and $OUT/y.log\n"
        )
        (root / "src/writer.py").write_text('open(out / "written.log", "w")\n')
        (root / "src/writer.rs").write_text(
            'const RUN_LOG: &str = "const-run.log";\nconst READ_LOG: &str = "const-read.log";\n'
            'fn f(dir: &Path) { fs::write(dir.join(RUN_LOG), "data"); read(dir.join("joined.log")); }\n'
            'let a = format!("{dir}/interpolated.log"); let b = "target/run/targeted.log";\n'
            'let c = ("tuple.log", 3); let d = "fixed/dir/fixed.log";\n'
        )
        (root / "docs/written.md").write_text(
            "`const-run.log`, `joined.log`, `interpolated.log`, `targeted.log`\n"
            "`const-read.log`, `tuple.log`, `fixed.log`\n"
        )
        (root / "docs/sub").mkdir()
        (root / "docs/sub/local.md").write_text("`./good.md`, `./scripts/kept.sh` and `./local.md`\n")
        (root / "data/evidence.json").write_text(json.dumps({"inputs": ["notes/kept-receipt.md", "gone-receipt.md"]}))
        (root / ".jit/issues/b.json").write_text(json.dumps({"state": "ready", "description": "see `open-gap.out`"}))
        (root / ".jit/issues/c.json").write_text(json.dumps({"state": "done", "description": "see `done-gap.out`"}))
        (root / ".jit/issues/f.json").write_text(json.dumps({"state": "done", "description": "see `unlisted.out`"}))
        (root / "notes").mkdir()
        (root / "notes/kept-receipt.md").write_text("")
        (root / "AGENTS.md").write_text(PROJECTION_TEXT.format(ids="- **kept-rule** — kept\n"))
        (root / ".jit/index.json").write_text("{}")
        (root / "docs/invariants.md").write_text("`@/inv/kept-rule`, @/invariant/kept-rule, @/inv/gone-rule\n")
        (root / ".jit/issues/d.json").write_text(json.dumps({"state": "ready", "description": "@/invariant/gone-open"}))
        (root / ".jit/issues/e.json").write_text(json.dumps({"state": "done", "description": "@/inv/gone-closed"}))
        (root / ".gitignore").write_text("dev/ignored/\ntarget/\n*.profraw\n")
        (root / "docs/bare.md").write_text(
            "`absent-name.rs`, `good.md`, `self.id`, `run.profraw` and `notes/absent-note.txt`\n"
            "the probe left table.csv and fix.patch; plain absent-prose.md and absent.txt\n"
        )
        (root / "scripts").mkdir()
        (root / "scripts/kept.sh").write_text("")
        (root / "scripts/reference-exceptions.toml").write_text(
            '[[exception]]\npath = ".jit/issues/p*"\nplanned = ["crates/"]\nreason = "plans"\n'
            '[[exception]]\npath = ".jit/issues/[a-e].json"\nhistory = "closed"\nreason = "history"\n'
            '[[exception]]\npath = ["docs/listed-a.md", "docs/listed-b.md"]\nreason = "listed"\n'
        )
        (root / "crates").mkdir()
        (root / "crates/removed.rs").write_text("")
        (root / "crates/moved.rs").write_text("")
        (root / "docs/sub/deep.md").write_text("`sub/local.md` from an enclosing directory\n")
        (root / "notes/suffix.md").write_text("`sub/local.md` only by suffix\n")
        (root / "dev").mkdir()
        (root / "dev/plan.json").write_text(json.dumps({"touches": [
            "absent_module.rs", "kept.sh", "a `gone.rs` mention", "prose about lib.rs here",
        ]}))
        (root / "data/plan.json").write_text(json.dumps({"touches": ["absent_outside.rs"]}))
        git(root, "add", ".")
        git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "a", "--no-verify")
        git(root, "rm", "-q", "crates/removed.rs")
        git(root, "mv", "crates/moved.rs", "crates/elsewhere.rs")
        (root / ".jit/issues/p.json").write_text(json.dumps({
            "state": "ready",
            "description": "creates crates/planned.rs, restores crates/removed.rs, edits crates/moved.rs",
        }))
        git(root, "add", ".")
        git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "b", "--no-verify")
        removed_parent = git(root, "rev-parse", "--short", "HEAD^").strip()
        notes = []
        faults = check(root, root / ".jit", notes)
    assert not notes, notes
    assert any("bad-link.md" in f for f in faults), faults
    assert not any(f.endswith((": docs", ": dev/$template", "x.pdf")) for f in faults), faults
    assert sum("host-local" in f for f in faults) == 6, faults
    assert {f for f in faults if f.startswith("docs/temp.md")} == {
        "docs/temp.md:1: host-local path /tmp/bench/run.csv",
        "docs/temp.md:2: host-local path /var/tmp/alice/run.json",
        "docs/temp.md:5: host-local path /tmp/charon"}, faults
    assert sum("tilde.md" in f for f in faults) == 1, faults
    assert [f for f in faults if "dot-root.md" in f] == ["docs/dot-root.md:1: .jit/absent.toml"], faults
    assert not any(f.startswith("docs/listed-") for f in faults), faults
    assert any("pkg/Cargo.toml" in f and "absent-crate" in f for f in faults), faults
    assert not any("pkg/Cargo.toml" in f and "docs" in f for f in faults), faults
    for target in ("dev/gone/after-newline.md", "../issue-link.md", "gone/issue.md", "dev/gone-document.md",
                   "docs/gone-asset.json", "dev/gone-missing.md"):
        assert any(f.startswith(".jit/issues/a.json") and target in f for f in faults), (target, faults)
    assert any("missing/file.txt" in f for f in faults), faults
    assert any("scripts/absent.sh" in f for f in faults), faults
    assert any("rooted.md" in f and "absent.md" in f for f in faults), faults
    assert not any("rooted.md" in f and "good.md" in f for f in faults), faults
    assert any("src/lib.rs" in f and "docs/absent.txt" in f for f in faults), faults
    assert not any("../docs/good.md" in f for f in faults), faults
    assert any("gone/file.json" in f and "inline" in f for f in faults), faults
    assert not any("docs/good.md" in f and "inline" in f for f in faults), faults
    assert any("dev/gone/file.json" in f for f in faults), faults
    assert not any("ignored.md" in f for f in faults), faults
    unwritten = [f.split(": ", 1)[1] for f in faults if f.startswith("docs/written.md:")]
    assert unwritten == ["joined.log", "interpolated.log", "targeted.log",
                         "const-read.log", "tuple.log", "fixed.log"], unwritten
    local = [f.split(": ", 1)[1] for f in faults if f.startswith("docs/sub/local.md:")]
    assert local == ["docs/sub/good.md"], local
    data = [f for f in faults if f.startswith("data/")]
    for expected in (
        "data/fixture.json:3: gap-packages/guava-3.21",
        "data/fixture.json:9: absent/camel",
        "data/config.toml:1: absent/listed.txt",
        "data/config.toml:3: dev/gone-results",
        "data/workflow.yml:2: missing/cache",
        "data/workflow.yml:7: absent/listed-yaml",
    ):
        assert expected in data, (expected, data)
    assert len(data) == 7, data
    evidence = [f.split(":", 1)[1] for f in faults if f.startswith("docs/evidence.md:")]
    assert evidence == [
        "1: f5_wave_resource_usage.log",
        "2: docs/hip/architecture_compile_evidence-v1.log",
        "3: gap.out",
        "3: run.stdout",
        "4: make-receipt.py",
        "4: receipt-inventory.md",
        "5: kept.log",
    ], evidence
    assert "data/evidence.json:1: gone-receipt.md" in faults, faults
    assert not any("kept-receipt" in f for f in faults), faults
    assert any(f.startswith(".jit/issues/b.json") and "open-gap.out" in f for f in faults), faults
    assert not any(f.startswith(".jit/issues/c.json") for f in faults), faults
    assert ".jit/issues/f.json:1: unlisted.out" in faults, faults
    assert not any("src/writer.py" in f for f in faults), faults
    assert [f for f in faults if "invariants.md" in f] == ["docs/invariants.md:1: @/inv/gone-rule"], faults
    assert ".jit/issues/d.json:1: @/inv/gone-open" in faults, faults
    assert not any(f.startswith(".jit/issues/e.json") for f in faults), faults
    bare = [f.split(": ", 1)[1] for f in faults if f.startswith("docs/bare.md:")]
    assert bare == ["absent-name.rs", "docs/notes/absent-note.txt", "table.csv", "fix.patch"], bare
    assert (".jit/issues/p.json:1: crates/removed.rs — removed in history; "
            f"write it as `{removed_parent}:crates/removed.rs`") in faults, faults
    assert not any("crates/planned.rs" in f for f in faults), faults
    assert (".jit/issues/p.json:1: crates/moved.rs — removed in history; "
            f"write it as `{removed_parent}:crates/moved.rs`") in faults, faults
    assert "notes/suffix.md:1: notes/sub/local.md" in faults, faults
    assert not any(f.startswith("docs/sub/deep.md") for f in faults), faults
    assert [f for f in faults if f.startswith("dev/plan.json")] == [
        "dev/plan.json:1: absent_module.rs", "dev/plan.json:1: kept.sh", "dev/plan.json:1: gone.rs",
    ], faults
    assert not any("absent_outside.rs" in f for f in faults), faults
    layout_self_test()
    scope_self_test()
    worktree_self_test()
    linked_target_self_test()


def linked_target_self_test() -> None:
    """Directory links answer as the directories they stand for; file links refuse.

    Each case runs with every directory link once a real directory and once a
    link: an ignored name beyond a directory link at the top (`target`) or
    nested (`nested/out`, ruled by `nested/.gitignore`) passes, a name beyond
    a file link at the top or nested under a directory link faults, a plain
    ignored name passes, and an absent unignored path faults. Rules from
    `info/exclude` and a relative `core.excludesFile` apply beyond a directory
    link; a linked `.gitignore`, which git does not read, does not, and a
    directory rule does not match a final file link beyond a directory link.
    """
    names = {
        "target/doc/kept/index.html": True,
        "nested/out/report.html": True,
        "docs/plain.profraw": True,
        "excluded/report.html": True,
        "personal/report.html": True,
        "linked-rules/out/report.html": False,
        "CLAUDE.md/missing.profraw": False,
        "target/file-link/missing.profraw": False,
        "dev/absent.md": False,
    }
    for linked in (False, True):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "repository"
            (root / "nested").mkdir(parents=True)
            git(root, "init", "-q", "-b", "main")
            (root / ".gitignore").write_text("/.jit/\ntarget/\n*.profraw\n")
            (root / "nested/.gitignore").write_text("out/\n")
            (root / "linked-rules").mkdir()
            (root / "linked-rules/rules").write_text("out/\n")
            (root / "linked-rules/.gitignore").symlink_to("rules")
            (root / ".git/info").mkdir(exist_ok=True)
            (root / ".git/info/exclude").write_text("excluded/\n")
            (root / "excludes").write_text("personal/\n")
            (root / "plain").mkdir()
            (root / "plain/.gitignore").write_text("out/file-link/\n")
            git(root, "config", "core.excludesFile", "excludes")
            (root / "AGENTS.md").write_text(PROJECTION_TEXT.format(ids=""))
            (root / "CLAUDE.md").symlink_to("AGENTS.md")
            _commit(root, "main")
            data = root / ".jit"
            (data / "issues").mkdir(parents=True)
            git(data, "init", "-q", "-b", "main")
            (data / "index.json").write_text("{}")
            (data / "issues/kept.json").write_text(json.dumps({
                "state": "ready", "description": " ".join(f"`{name}`" for name in names),
            }))
            _commit(data, "store")
            places = ("target", "nested/out", "linked-rules/out", "excluded", "personal", "plain/out")
            for place in places:
                if linked:
                    elsewhere = Path(directory) / place.replace("/", "-")
                    elsewhere.mkdir()
                    (root / place).symlink_to(elsewhere, target_is_directory=True)
                else:
                    (root / place).mkdir()
            (root / "target/file-link").symlink_to(root / "AGENTS.md")
            (root / "plain/out/file-link").symlink_to(root / "AGENTS.md")
            # The link exists, so `check` knows it; the query alone must refuse it.
            assert not ignored(root, "plain/out/file-link"), linked
            faults = check(root, data)
            assert sorted(faults) == sorted(
                f".jit/issues/kept.json:1: {name}" for name, passes in names.items() if not passes
            ), (linked, faults)


PROJECTION_TEXT = "# Agents\n<!-- jit:invariants:begin -->\n{ids}<!-- jit:invariants:end -->\n"


def _commit(root: Path, message: str) -> str:
    git(root, "add", "-A")
    git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", message, "--no-verify")
    return git(root, "rev-parse", "HEAD").strip()


def historical_self_test() -> None:
    """Issue prose and tracker Markdown pin paths to ancestors, removed ones included."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        git(root, "init", "-q", "-b", "main")
        (root / ".gitignore").write_text("/.jit/\n")
        (root / "README.md").write_text("")
        empty = _commit(root, "empty")
        (root / "benchmarks/expected").mkdir(parents=True)
        (root / "benchmarks/expected/values.csv").write_text("values\n")
        (root / "Cargo.toml").write_text("")
        (root / STORE).mkdir()
        (root / STORE / "missing.json").write_text("{}")
        git(root, "add", "-f", ".jit/missing.json")
        parent = _commit(root, "held")
        short = git(root, "rev-parse", "--short", parent).strip()
        git(root, "rm", "-qr", "benchmarks", STORE)
        _commit(root, "removed")
        git(root, "checkout", "-q", "-b", "feature")
        (root / "dev").mkdir()
        (root / "dev/branch-only.md").write_text("")
        branch = _commit(root, "branch only")
        git(root, "checkout", "-q", "main")
        # A local ref whose name is hexadecimal cannot redirect an object prefix.
        git(root, "branch", short, branch)
        data = root / STORE
        (data / "issues").mkdir(parents=True)
        git(data, "init", "-q", "-b", "main")
        (data / STORE_INDEX).write_text("{}")
        (data / ".gitignore").write_text("/scratch/\n")

        path = ".jit/issues/test.json"

        def found(prose: str) -> list[str]:
            (root / path).write_text(json.dumps({"state": "ready", "description": prose}))
            faults = check(root, data)
            (root / path).unlink()
            return faults

        for spelling in ("`{}:{}`", "[reference]({}:{})"):
            assert not found(spelling.format(short, "Cargo.toml"))
            assert found(spelling.format(short, "missing-review-file.toml")) == [
                f"{path}:1: {short}:missing-review-file.toml — commit does not hold the path"
            ]
        for target in (
            ".jit/index.json", "docs/../.jit/index.json", "./.jit/index.json", ".jit/scratch/temporary.txt",
        ):
            assert not found(f"`{short}:{target}`"), target
            assert not found(f"`{branch}:{target}`"), target
            assert not found(f"[reference]({short}:{target})"), target
        assert found(f"`{short}:docs/../.jit/missing.json`") == [
            f"{path}:1: .jit/missing.json"
        ]
        for target in ("benchmarks/expected", "benchmarks/expected/", "benchmarks/expected/values.csv"):
            normalized = target.rstrip("/")
            faults = found(f"`{target}`")
            assert faults == [
                f"{path}:1: {normalized} — removed in history; write it as `{short}:{normalized}`"
            ], (target, faults)
            for revision in (parent, short):
                for prose in (f"`{revision}:{target}`", f"see {revision}:{target}"):
                    assert not found(prose), (revision, target)
                assert not found(f"[reference]({revision}:{target})"), (revision, target)
            assert found(f"`{branch}:{target}`") == [
                f"{path}:1: {branch}:{normalized} — commit not an ancestor of HEAD"
            ]
            assert found(f"`{empty}:{target}`") == [
                f"{path}:1: {empty}:{normalized} — commit does not hold the path"
            ]
            # A four-character prefix is deliberately not a commit form.
            assert found(f"`{parent[:4]}:{target}`") == found(f"`{target}`")
        for target in (
            "benchmarks/expected/./values.csv",
            "benchmarks/../benchmarks/expected/values.csv",
            "./benchmarks/expected/values.csv",
            "././benchmarks/expected/values.csv",
            ".jit/../benchmarks/expected/values.csv",
        ):
            assert not found(f"`{short}:{target}`"), target
            assert not found(f"see {short}:{target}"), target
            assert not found(f"[reference]({short}:{target})"), target
        assert found(f"`{empty}:./benchmarks/expected/values.csv`") == [
            f"{path}:1: {empty}:benchmarks/expected/values.csv — commit does not hold the path"
        ]
        for escaping in (
            "benchmarks/../../benchmarks/expected/values.csv", "./../benchmarks/expected/values.csv",
        ):
            assert found(f"`{short}:{escaping}`") == [
                f"{path}:1: {short}:{escaping} — commit does not hold the path"
            ]
        assert found(f"`{short}:benchmarks/expected` and `benchmarks/expected`") == [
            f"{path}:1: benchmarks/expected — removed in history; "
            f"write it as `{short}:benchmarks/expected`"
        ]
        # A tracker Markdown document follows the rule of issue prose.
        (data / "docs").mkdir()
        document = data / "docs/restored.md"
        stored = ".jit/docs/restored.md"
        values = "benchmarks/expected/values.csv"
        document.write_text(
            f"`{short}:{values}`\n[values]({parent}:{values})\n`{values}`\n"
            f"`{branch}:{values}`\n`{empty}:{values}`\n`{short}:missing-review-file.toml`\n"
        )
        assert sorted(check(root, data)) == sorted([
            f"{stored}:3: {values} — removed in history; write it as `{short}:{values}`",
            f"{stored}:4: {branch}:{values} — commit not an ancestor of HEAD",
            f"{stored}:5: {empty}:{values} — commit does not hold the path",
            f"{stored}:6: {short}:missing-review-file.toml — commit does not hold the path",
        ]), check(root, data)
        document.unlink()
        # Other store files keep plain-path rules.
        (data / "docs/restored.txt").write_text(f"{short}:{values}\n")
        assert check(root, data) == [f".jit/docs/restored.txt:1: {values}"], check(root, data)
        (data / "docs/restored.txt").unlink()
        (root / "README.md").write_text(f"`{parent}:benchmarks/expected`\n")
        assert check(root, data) == ["README.md:1: benchmarks/expected"]


ROUTE_CASES = {
    # MARKDOWN_LINK
    "docs/link-own.md": ("[a](present.md) [b](missing-own.md)", ["1: docs/missing-own.md"]),
    "docs/link-dot.md": ("[a](./missing-dot.md)", ["1: docs/missing-dot.md"]),
    "docs/link-root.md": ("[a](/docs/missing-root.md)", ["1: docs/missing-root.md"]),
    "docs/link-in.md": (
        "[a](../.jit/reference/missing-in.md) [b](../.jit/reference/present.md) [c](../.jit/tmp/x.md)",
        ["1: .jit/reference/missing-in.md"],
    ),
    ".jit/reference/link-out.md": (
        "[a](../../docs/missing-out.md) [b](../../docs/present.md) [c](../../target/x.md)",
        ["1: docs/missing-out.md"],
    ),
    ".jit/reference/a.md": ("[a](target/missing.md)", ["1: .jit/reference/target/missing.md"]),
    "docs/b.md": ("[b](.jit/tmp/x.md)", ["1: docs/.jit/tmp/x.md"]),
    "docs/link-above.md": ("[a](../../scripts/x.sh)", ["1: ../../scripts/x.sh"]),
    # RELATIVE_PATH
    "docs/sub/rel-own.md": ("see ../present.md and ../missing-rel.md", ["1: docs/missing-rel.md"]),
    "docs/rel-in.md": (
        "see ../.jit/reference/missing-rel-in.md, ../.jit/reference/present.md, ../.jit/tmp/x.md",
        ["1: .jit/reference/missing-rel-in.md"],
    ),
    ".jit/reference/rel-out.md": (
        "see ../../docs/missing-rel-out.md, ../../docs/present.md, ../../target/x.md",
        ["1: docs/missing-rel-out.md"],
    ),
    "docs/rel-above.md": ("see ../../scripts/x.sh", ["1: ../../scripts/x.sh"]),
    # REPOSITORY_PATH, from the root wherever it stands
    ".jit/reference/repo-own.md": (
        "see docs/missing-repo.md and docs/present.md", ["1: docs/missing-repo.md"]
    ),
    "docs/repo-root.md": ("see /docs/missing-repo-root.md", ["1: docs/missing-repo-root.md"]),
    "docs/repo-in.md": (
        "see docs/../.jit/reference/missing-repo-in.md and docs/../.jit/tmp/x.md",
        ["1: .jit/reference/missing-repo-in.md"],
    ),
    ".jit/reference/repo-out.md": (
        "see .jit/../docs/missing-repo-out.md and .jit/../target/x.md",
        ["1: docs/missing-repo-out.md"],
    ),
    "docs/repo-above.md": ("see docs/../../x/y.md", ["1: docs/../../x/y.md"]),
    # DOT_PATH, a command spelling run from the root
    ".jit/reference/dot-own.md": ("run ./docs/missing-dot-own.md", ["1: docs/missing-dot-own.md"]),
    "docs/dot-in.md": (
        "see ./docs/../.jit/reference/missing-dot-in.md and ./.jit/tmp/x.md",
        ["1: .jit/reference/missing-dot-in.md"],
    ),
    ".jit/reference/dot-out.md": (
        "see ./.jit/../docs/missing-dot-out.md and ./.jit/../target/x.md",
        ["1: docs/missing-dot-out.md"],
    ),
    "docs/dot-above.md": ("see ./../x/y.md", ["1: ./../x/y.md"]),
    # INLINE_PATH, and the backticked evidence kinds of the same names
    "docs/inline-own.md": ("`sub/missing-inline.md`", ["1: docs/sub/missing-inline.md"]),
    "crates/a/docs/inline-enclosing.md": ("`src/present.txt`", []),
    "docs/inline-dot.md": ("`./missing-inline-dot.md`", ["1: docs/missing-inline-dot.md"]),
    "docs/inline-owned.md": ("`docs/missing-inline-owned.md`", ["1: docs/missing-inline-owned.md"]),
    ".jit/reference/inline-store.md": ("`target/x.md`", ["1: .jit/reference/target/x.md"]),
    # Evidence names
    "docs/ev-own.md": ("wrote results/run.log", ["1: docs/results/run.log"]),
    "docs/ev-dot.md": ("wrote ./run.log", ["1: docs/run.log"]),
    "docs/ev-root.md": ("wrote /docs/run-root.log", ["1: docs/run-root.log"]),
    ".jit/reference/ev-store.md": ("wrote target/run.log", ["1: .jit/reference/target/run.log"]),
    # Path-named data members, read from the root or the file's directory
    "scripts/data-own.json": (
        '{"path": "sub/missing-data", "dir": "./sub/missing-dot", "file": "../.jit/reference/missing-data", "root": "../.jit/tmp/x"}',
        ["1: sub/missing-data", "1: sub/missing-dot", "1: .jit/reference/missing-data"],
    ),
    ".jit/reference/data-out.json": (
        '{"path": "../../docs/missing-data", "dir": "../../target/x"}', ["1: docs/missing-data"]
    ),
    "scripts/data-above.json": ('{"path": "../../x/y"}', ["1: ../../x/y"]),
    # CARGO_PATH; its `path` members are also data members
    "crates/a/Cargo.toml": (
        '[dependencies]\nb = { path = "../missing-crate" }\n'
        'd = { path = "../../.jit/missing-cargo" }\ne = { path = "../../../x" }\n',
        ["2: crates/missing-crate", "3: .jit/missing-cargo", "4: ../../../x"],
    ),
    "crates/c/Cargo.toml": (
        '[dependencies]\nx = { path = "./missing-x" }\ny = { path = "./present-x" }\n'
        'b = { path = "../missing-b" }\nc = { path = "../a" }\nd = { path = "benchmarks/missing-cb" }\n',
        ["2: crates/c/missing-x", "4: crates/missing-b", "6: crates/c/benchmarks/missing-cb"],
    ),
    # One spelling two extractors match belongs to the one whose base it names
    "docs/link-repo.md": ("[a](docs/missing-lr.md)", ["1: docs/docs/missing-lr.md"]),
    "docs/link-dot-path.md": ("[a](./docs/missing-ld.md)", ["1: docs/docs/missing-ld.md"]),
    "docs/link-ev.md": ("[a](docs/run-link.log)", ["1: docs/docs/run-link.log"]),
    "crates/a/src/repo.rs": ('include_str!("docs/missing-inc.md");', ["1: crates/a/src/docs/missing-inc.md"]),
    "scripts/data-repo.json": ('{"path": "docs/x-data"}', []),
    "scripts/data-ev.json": ('{"log_path": "results/run-data.log"}', ["1: results/run-data.log"]),
    "scripts/data.yaml": ("path: ./docs/x-yaml\n", []),
    "scripts/store.yaml": (
        "path: .jit/reference/missing.md\n# See .jit/reference/missing.md\n",
        ["2: .jit/reference/missing.md"],
    ),
    "scripts/guide.toml": ('path = "docs/guide"\n# See docs/guide.md\n', ["2: docs/guide.md"]),
    "scripts/data-note.json": ('{"path": "docs/x-data", "note": "docs/x-data"}', ["1: docs/x-data"]),
    "crates/d/Cargo.toml": (
        "[dependencies]\nmissing = { path = '../absent' }\npresent = { path = '../a' }\n",
        ["2: crates/absent"],
    ),
    "README.md": ("`notes/../.jit/missing.md` and `notes/../docs/present.md`", ["1: .jit/missing.md"]),
    "docs/inline-above.md": ("`a/../../../x.md`", ["1: a/../../../x.md"]),
    "docs/ev-dotdot.md": ("wrote results/../run-dd.log", ["1: docs/run-dd.log"]),
    "docs/elided.md": ("`derived/.../claim.json` and derived/.../run.log", []),
    # RUST_INCLUDE
    "crates/a/src/lib.rs": (
        'include_str!("missing.txt");\ninclude_str!("./present.txt");\n'
        'include_str!("./missing-dot.txt");\n'
        'include_str!("../../../.jit/reference/missing-include.md");\n'
        'include_str!("../../../../x");\n',
        ["1: crates/a/src/missing.txt", "3: crates/a/src/missing-dot.txt",
         "4: .jit/reference/missing-include.md", "5: ../../../../x"],
    ),
    # Issue prose, document entries and their assets, from the root
    ".jit/issues/routes.json": (json.dumps({
        "state": "ready",
        "description": "see ./docs/missing-prose.md and [a](../x.md)",
        "documents": [
            {"path": "./docs/missing-doc.md"},
            {"path": "/docs/missing-doc-root.md"},
            {"path": "docs/../.jit/reference/missing-doc-in.md"},
            {"path": ".jit/../docs/missing-doc-out.md"},
            {"path": "./.jit/tmp/x.md"},
            {"path": ".jit/../target/x.md"},
            {"path": "../x.md"},
            {"path": "docs/present.md", "assets": [
                {"asset_type": "local", "resolved_path": "./docs/missing-asset.md"},
                {"asset_type": "local", "resolved_path": "./.jit/tmp/asset.md"},
                {"asset_type": "local", "resolved_path": "docs/../../x"},
            ]},
        ],
    }), [
        "1: docs/missing-prose.md", "1: ../x.md",
        "0: docs/missing-doc.md", "0: docs/missing-doc-root.md",
        "0: .jit/reference/missing-doc-in.md", "0: docs/missing-doc-out.md", "0: ../x.md",
        "0: docs/missing-asset.md", "0: docs/../../x",
    ]),
}


def route_faults() -> dict[str, list[str]]:
    """The faults of each `ROUTE_CASES` file, as `line: target`.

    The code repository ignores `target/` and `/.jit/`; the store is its own
    repository and ignores `/tmp/`.
    """
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        git(root, "init", "-q", "-b", "main")
        (root / ".gitignore").write_text("target/\n/.jit/\n")
        data = root / STORE
        data.mkdir()
        git(data, "init", "-q", "-b", "main")
        (data / STORE_INDEX).write_text("{}")
        (data / ".gitignore").write_text("/tmp/\n")
        for name in (
            "docs/present.md", "scripts/x.sh", "crates/a/src/present.txt", ".jit/reference/present.md",
            "crates/c/present-x/lib.rs", "scripts/docs/x-data", "scripts/docs/x-yaml",
            "scripts/.jit/reference/missing.md", "scripts/docs/guide",
        ):
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text("")
        for name, (text, _) in ROUTE_CASES.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(text)
        _commit(root, "main")
        faults = check(root, data)
    assert not [f for f in faults if f.split(":", 1)[0] not in ROUTE_CASES], faults
    return {
        name: sorted(f.removeprefix(f"{name}:") for f in faults if f.startswith(f"{name}:"))
        for name in ROUTE_CASES
    }


def trailing_self_test() -> None:
    """Sentence punctuation after a path is stripped; a final `..` is kept."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "mounted"
        root.mkdir()
        git(root, "init", "-q", "-b", "main")
        (root / ".gitignore").write_text("/.jit/\n")
        (root / "README.md").write_text("See .jit/missing/target/..\n")
        _commit(root, "main")
        (root / STORE).mkdir()
        git(root / STORE, "init", "-q", "-b", "main")
        (root / STORE / STORE_INDEX).write_text("{}")
        (root / STORE / ".gitignore").write_text("target/\n")
        faults = check(root, root / STORE)
        assert faults == ["README.md:1: .jit/missing"], faults
        root = Path(directory) / "bare"
        root.mkdir()
        git(root, "init", "-q", "-b", "main")
        (root / "README.md").write_text("The repository root is .jit/..\n")
        _commit(root, "main")
        notes = []
        faults = check(root, root / STORE, notes)
        assert not faults, faults
        assert notes == ["check-references: 0 tracker reference(s) left unchecked: "
                         "no store index at the data root"], notes


def route_self_test() -> None:
    """Each spelling reaches every route once, as one path resolved from its own base."""
    for name, found in route_faults().items():
        assert found == sorted(ROUTE_CASES[name][1]), (name, found)
    planned = [{"path": "docs/a.md", "planned": ["docs/"]}]
    assert not excepted(Path("/checkout"), "docs/a.md:1: docs/../../x", planned)


def layout_self_test() -> None:
    """The store tracked by its own repository, outside the root, and absent."""
    references = (
        "see .jit/issues/kept.json, .jit/absent.json and .jit/tmp/run.txt\n"
        "@/inv/kept-rule and @/invariant/gone-rule\n"
    )

    def code(root: Path, ignore: str = "") -> None:
        git(root, "init", "-q", "-b", "main")
        (root / "docs").mkdir()
        (root / "docs/refs.md").write_text(references)
        (root / "AGENTS.md").write_text(PROJECTION_TEXT.format(ids="- **kept-rule** — kept\n"))
        (root / ".gitignore").write_text(ignore)

    def store(data: Path, issues: dict[str, dict]) -> None:
        data.mkdir(parents=True, exist_ok=True)
        git(data, "init", "-q", "-b", "main")
        (data / "index.json").write_text("{}")
        (data / ".gitignore").write_text("/tmp/\n/target/\n")
        (data / "issues").mkdir()
        for name, issue in issues.items():
            (data / f"issues/{name}.json").write_text(json.dumps(issue))
        _commit(data, "store")
        # Untracked and unignored, so a file of the store.
        (data / "issues/untracked.json").write_text(json.dumps({"state": "done"}))

    with tempfile.TemporaryDirectory() as directory:
        # The store in its own repository, mounted where the code ignores it.
        root = Path(directory) / "own"
        root.mkdir()
        code(root, "/.jit/\n")
        (root / "refs.md").write_text("")
        main = _commit(root, "main")
        git(root, "checkout", "-q", "-b", "feature")
        (root / "dev").mkdir()
        (root / "dev/branch-only.md").write_text("")
        (root / ".jit").mkdir()
        (root / ".jit/branch-only.toml").write_text("code branch tracker path\n")
        (root / ".jit/pinned-only.toml").write_text("code branch tracker path\n")
        git(root, "add", "dev/branch-only.md")
        git(root, "add", "-f", ".jit/branch-only.toml", ".jit/pinned-only.toml")
        feature = _commit(root, "feature")
        git(root, "checkout", "-q", "main")
        document = "dev/branch-only.md"
        store(root / ".jit", {
            "kept": {"state": "ready", "description": "names docs/missing.md and dev/branch-only.md"},
            "missing-tracker": {
                "state": "done",
                "description": "names .jit/branch-only.toml",
                "documents": [{"path": ".jit/branch-only.toml"}],
            },
            "pinned-tracker": {
                "state": "done",
                "documents": [{"path": ".jit/pinned-only.toml", "commit": feature}],
            },
            "pinned": {"state": "done", "documents": [{"path": document, "commit": feature}]},
            "unpinned": {"state": "done", "documents": [{"path": document, "commit": None}]},
            "asset": {"state": "done", "documents": [{
                "path": "docs/refs.md", "commit": feature,
                "assets": [{"asset_type": "local", "resolved_path": document}],
            }]},
            "stale-pin": {"state": "done", "documents": [{"path": document, "commit": main}]},
            "nowhere": {"state": "done", "documents": [{"path": "dev/nowhere.md", "commit": None}]},
        })
        notes = []
        faults = check(root, root / ".jit", notes)
        assert sorted(faults) == sorted([
            "docs/refs.md:1: .jit/absent.json",
            "docs/refs.md:2: @/inv/gone-rule",
            ".jit/issues/kept.json:1: docs/missing.md",
            ".jit/issues/kept.json:1: dev/branch-only.md",
            ".jit/issues/missing-tracker.json:1: .jit/branch-only.toml",
            ".jit/issues/missing-tracker.json:0: .jit/branch-only.toml",
            ".jit/issues/pinned-tracker.json:0: .jit/pinned-only.toml",
            ".jit/issues/stale-pin.json:0: dev/branch-only.md",
            ".jit/issues/unpinned.json:0: dev/branch-only.md",
            ".jit/issues/nowhere.json:0: dev/nowhere.md",
        ]), faults
        assert not notes, notes

        spellings = (
            ".jit/{}", "./.jit/{}", "/.jit/{}", "dev/../.jit/{}",
            ".jit/./{}", ".jit/../.jit/{}", "./dev/../.jit/{}",
        )
        for spelling in spellings:
            missing = spelling.format("branch-only.toml")
            kept = spelling.format("index.json")
            output = spelling.format("target/review.txt")
            for target, present in ((missing, False), (kept, True), (output, True)):
                prose = f"[reference]({target})\nnames {target}"
                (root / "refs.md").write_text(prose)
                for commit in (None, feature):
                    record = {
                        "state": "ready",
                        "description": prose,
                    }
                    for document in (
                        {"path": target, "commit": commit},
                        {"path": ".jit/index.json", "commit": commit, "assets": [
                            {"asset_type": "local", "resolved_path": target},
                        ]},
                    ):
                        record["documents"] = [document]
                        path = root / ".jit/issues/spellings.json"
                        path.write_text(json.dumps(record))
                        faults = check(root, root / ".jit")
                        found = [f for f in faults
                                 if f.startswith(".jit/issues/spellings.json:")]
                        prose_faults = [f for f in faults if f.startswith("refs.md:")]
                        if present:
                            assert not found and not prose_faults, (target, document, found, prose_faults)
                        else:
                            assert f".jit/issues/spellings.json:0: {_reference('', target)}" in found, (
                                target, document, found
                            )
                            for line in (1, 2):
                                assert any(f.startswith(f".jit/issues/spellings.json:{line}: ")
                                           for f in found), (target, document, found)
                                assert any(f.startswith(f"refs.md:{line}: ")
                                           for f in prose_faults), (target, prose_faults)
        (root / ".jit/issues/spellings.json").unlink()
        (root / "refs.md").write_text("")

        aliases = Path(directory) / "aliases"
        aliases.mkdir()
        dotdot = aliases / "../own/.jit"
        symlink = Path(directory) / "shared-store"
        symlink.symlink_to(root / ".jit", target_is_directory=True)
        for spelling in (dotdot, symlink):
            data = data_root(root, {"JIT_DATA_DIR": str(spelling)})
            notes = []
            faults = check(root, data, notes)
            assert ".jit/issues/kept.json:1: docs/missing.md" in faults, faults
            assert not notes, notes

        # The store outside the root, named by the data root.
        root = Path(directory) / "outside"
        root.mkdir()
        code(root)
        (root / ".jit/issues").mkdir(parents=True)
        (root / ".jit/issues/tracked.json").write_text(json.dumps({"description": "dev/gone.md"}))
        _commit(root, "main")
        data = Path(directory) / "shared store "
        store(data, {"kept": {"state": "ready", "description": "names docs/missing.md"}})
        notes = []
        faults = check(root, data, notes)
        assert sorted(faults) == sorted([
            "docs/refs.md:1: .jit/absent.json", "docs/refs.md:2: @/inv/gone-rule",
            ".jit/issues/kept.json:1: docs/missing.md",
        ]), faults
        assert not notes, notes

        # No store: tracker references pass and are counted.
        root = Path(directory) / "bare"
        root.mkdir()
        code(root)
        (root / "refs.md").write_text("\n".join(
            f"[reference](/{spelling.format('absent.json').lstrip('/')})"
            for spelling in spellings
        ))
        _commit(root, "main")
        notes = []
        faults = check(root, root / ".jit", notes)
        assert faults == ["docs/refs.md:2: @/inv/gone-rule"], faults
        assert notes == ["check-references: 3 tracker reference(s) left unchecked: "
                         "no store index at the data root"], notes
        for spelling in spellings:
            target = spelling.format("absent.json")
            known = Unchecked(set())
            assert not issue_faults(".jit/issues/test.json", json.dumps({
                "description": f"[reference]({target})\nnames {target}",
                "documents": [{"path": target, "commit": "HEAD", "assets": [
                    {"asset_type": "local", "resolved_path": target},
                ]}],
            }), known, trees=Trees(root)), target
            assert known.tracker == {".jit/absent.json"}, (target, known.tracker)
    route_self_test()
    trailing_self_test()
    root = Path("/checkout")
    assert data_root(root, {}) == root / ".jit"
    assert data_root(root, {"JIT_DATA_DIR": "/shared/.jit"}) == Path("/shared/.jit")


def scope_self_test() -> None:
    """Each scope preserves its part of the unscoped verdict."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "code"
        root.mkdir()
        git(root, "init", "-q", "-b", "main")
        (root / "README.md").write_text(
            ".jit/index.json and .jit/missing.json\n"
            "docs/missing.md and `tracker-writes.log`\n"
        )
        (root / "writer.py").write_text('open("code-writes.log", "w")')
        _commit(root, "code")
        data = Path(directory) / "store"
        data.mkdir()
        git(data, "init", "-q", "-b", "main")
        (data / STORE_INDEX).write_text("{}")
        (data / "record.md").write_text("docs/other-missing.md and `code-writes.log`\n")
        (data / "writer.py").write_text('open("tracker-writes.log", "w")')
        _commit(data, "store")

        def run(*args: str, mounted: bool = True) -> subprocess.CompletedProcess[str]:
            return subprocess.run(
                [sys.executable, "-B", str(Path(__file__).resolve()), *args], cwd=root,
                env={**os.environ, "JIT_DATA_DIR": str(data if mounted else root / STORE)},
                capture_output=True, text=True,
            )

        repository = run("--scope", "repository")
        tracker = run("--scope", "tracker")
        assert repository.returncode == tracker.returncode == 1, (repository, tracker)
        repo_faults = repository.stdout.splitlines()[:-1]
        tracker_faults = tracker.stdout.splitlines()[:-1]
        assert repo_faults == ["README.md:1: .jit/missing.json", "README.md:2: docs/missing.md"], repository
        assert tracker_faults == [".jit/record.md:1: docs/other-missing.md"], tracker
        assert sorted(repo_faults + tracker_faults) == sorted(check(root, data))
        absent = run("--scope", "repository", mounted=False)
        assert absent.returncode == 1 and absent.stdout.splitlines() == [
            "README.md:2: tracker-writes.log", "README.md:2: docs/missing.md",
            "check-references: 2 tracker reference(s) left unchecked: no store index at the data root",
            "check-references: 2 fault(s)",
        ], absent
        absent = run("--scope", "tracker", mounted=False)
        assert absent.returncode != 0 and str(root / STORE) in absent.stderr, absent
        for args in ((), ("--scope",), ("--scope", "unknown")):
            invalid = run(*args)
            assert invalid.returncode == 2 and "usage:" in invalid.stderr, invalid
            assert "{repository,tracker}" in invalid.stderr, invalid

        (data / "issues").mkdir()
        (data / "issues/broken.json").write_text("malformed")
        assert run("--scope", "repository").stdout == repository.stdout


def worktree_self_test() -> None:
    """A plain run gives guidance, and `JIT_DATA_DIR` mounts the shared store."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "primary checkout "
        root.mkdir()
        git(root, "init", "-q", "-b", "main")
        (root / ".gitignore").write_text("/.jit/\n")
        (root / "README.md").write_text("See .jit/index.json and .jit/missing.json\n")
        (root / "scripts").mkdir()
        (root / EXCEPTIONS).write_text(
            '[[exception]]\npath = ".jit/issues/*"\nhistory = "closed"\n'
            '[[exception]]\npath = ".jit/issues/*"\nplanned = ["docs/"]\n'
        )
        _commit(root, "main")
        data = root / STORE
        data.mkdir()
        git(data, "init", "-q", "-b", "main")
        (data / STORE_INDEX).write_text("{}")
        (data / "issues").mkdir()
        for name, state, prose in (
            ("open", "ready", "@/inv/missing-open; docs/planned.md; docs/branch-only.md; "
             "docs/removed-on-branch.md; dev/branch-only.md"),
            ("closed", "done", "@/inv/missing-closed; docs/missing.md"),
        ):
            (data / f"issues/{name}.json").write_text(json.dumps({
                "state": state, "description": prose,
            }))
        _commit(data, "store")
        linked = Path(directory) / "linked checkout "
        git(root, "worktree", "add", "-q", "--detach", str(linked))
        expected = sorted([
            "README.md:1: .jit/missing.json",
            ".jit/issues/open.json:1: @/inv/missing-open",
            ".jit/issues/open.json:1: dev/branch-only.md",
            ".jit/issues/closed.json:1: docs/missing.md",
        ])

        def same_faults() -> None:
            for checkout in (root, linked):
                notes = []
                faults = check(checkout, data, notes)
                assert sorted(faults) == expected, (checkout, faults)
                assert not notes, notes

        same_faults()
        assert data_root(linked, {}) == linked / ".jit", data_root(linked, {})
        assert data_root(linked, {"JIT_DATA_DIR": str(data)}) == data
        plain = subprocess.run(
            [sys.executable, "-B", str(Path(__file__).resolve()), "--scope", "repository"],
            cwd=linked, env={**os.environ, "JIT_DATA_DIR": ""}, capture_output=True, text=True,
        )
        assert plain.returncode == 0 and "scripts/tracker-env" in plain.stdout, plain
        (linked / ".jit").mkdir()
        try:
            data_root(linked, {})
            raise AssertionError("a worktree-local .jit is refused")
        except SystemExit as refusal:
            assert "of its own" in str(refusal), refusal
        (linked / ".jit").rmdir()
        git(root, "checkout", "-q", "-b", "feature")
        (root / "docs").mkdir()
        (root / "dev").mkdir()
        for name in ("docs/branch-only.md", "docs/removed-on-branch.md", "dev/branch-only.md"):
            (root / name).write_text("")
        _commit(root, "feature")
        git(root, "checkout", "-q", "main")
        same_faults()
        git(root, "checkout", "-q", "feature")
        git(root, "rm", "-q", "docs/removed-on-branch.md")
        _commit(root, "feature deletion")
        git(root, "checkout", "-q", "main")
        same_faults()
        git(root, "branch", "-D", "feature")
        same_faults()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--scope", choices=("repository", "tracker"))
    mode.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        print("check-references: self-test ok")
        return 0
    root = Path(git(Path.cwd(), "rev-parse", "--show-toplevel").removesuffix("\n"))
    notes = []
    faults = check(root, data_root(root), notes, scope=args.scope)
    for fault in faults:
        print(fault)
    for note in notes:
        print(note)
    print(f"check-references: {len(faults)} fault(s)" if faults else "check-references: ok")
    return 1 if faults else 0


if __name__ == "__main__":
    sys.exit(main())
