#!/usr/bin/env bash
# Regenerate the selected Rust arithmetic and check its Lean proofs.
# Install the pinned upstream pair with scripts/install-lean-tools.sh.
# Extraction limits and post-processing are documented in proofs/WORKAROUNDS.md.
# --inputs prints the repository paths whose content decides the check.
# --cargo-check compiles the extracted crates under the extraction's cfg
# without the Lean tools; it is the `lean-cfg-check` step of
# `./scripts/cargo-ci.sh --all`.
set -euo pipefail

case "$#:${1:-}" in
  0:) mode=check ;;
  1:--regenerate) mode=regenerate ;;
  1:--inputs) mode=inputs ;;
  1:--cargo-check) mode=cargo-check ;;
  *) echo "Usage: ./scripts/verify-lean.sh [--regenerate | --inputs | --cargo-check]" >&2; exit 2 ;;
esac

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"
PROOFS_DIR="$REPO_ROOT/proofs"
# The extracted crates and the scripts this check runs, relative to REPO_ROOT.
CORE_MANIFEST="crates/gf2-core/Cargo.toml"
ALGEBRA_MANIFEST="crates/gf2-algebra/Cargo.toml"
CODING_MANIFEST="crates/gf2-coding/Cargo.toml"
FIX_DUPES="scripts/fix-aeneas-dupes.py"
FIX_ALGEBRA="scripts/fix-aeneas-gf2algebra.py"
LAKE_BUILD="scripts/lake-build-strict.sh"
# The cfg of the extraction build and the cargo arguments of each extraction,
# shared by the Charon invocations and --cargo-check.
LEAN_CFG="--cfg=verify_lean"
CORE_CARGO_ARGS=(--manifest-path "$REPO_ROOT/$CORE_MANIFEST" --no-default-features)
ALGEBRA_CARGO_ARGS=(--manifest-path "$REPO_ROOT/$ALGEBRA_MANIFEST" --no-default-features --features "f5,f7")
CODING_CARGO_ARGS=(--manifest-path "$REPO_ROOT/$CODING_MANIFEST" --no-default-features --lib)

if [ "$mode" = cargo-check ]; then
  # `cargo rustc` passes the cfg to the primary package only, as Charon's
  # `--rustc-arg` does; RUSTFLAGS reaches the dependencies as well, as in the
  # gf2-algebra extraction. A separate target directory keeps the ordinary
  # build's cache valid.
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/lean-cfg-check"
  cargo rustc --profile check --lib "${CORE_CARGO_ARGS[@]}" -- "$LEAN_CFG"
  RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$LEAN_CFG" \
    cargo rustc --profile check --lib "${ALGEBRA_CARGO_ARGS[@]}" -- "$LEAN_CFG"
  cargo check "${CODING_CARGO_ARGS[@]}"
  exit 0
fi

list_inputs() {
  # Rust sources and build scripts for the non-dev dependency closure, plus
  # Cargo's resolution inputs, the check scripts and the Lean project.
  python3 - "$REPO_ROOT" "$CORE_MANIFEST" "$ALGEBRA_MANIFEST" "$CODING_MANIFEST" <<'PY' || return
import json
import os
import subprocess
import sys

root, manifests = sys.argv[1], sys.argv[2:]
packages, roots, pending = {}, set(), [os.path.join(root, m) for m in manifests]
paths = set()


def metadata(manifest):
    out = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1",
         "--manifest-path", manifest], check=True, stdout=subprocess.PIPE, text=True).stdout
    data = json.loads(out)
    roots.add(data["workspace_root"])
    for package in data["packages"]:
        manifest_path = package["manifest_path"]
        paths.add(manifest_path)
        packages[os.path.dirname(os.path.realpath(manifest_path))] = package
        # Cargo loads manifests outside the compiled dependency closure to
        # resolve the workspace, including path dev-dependencies.
        paths.update(os.path.join(dep["path"], "Cargo.toml")
                     for dep in package["dependencies"] if dep.get("path"))


crates = set()
while pending:
    directory = os.path.dirname(os.path.realpath(pending.pop()))
    if directory in crates:
        continue
    crates.add(directory)
    if directory not in packages:
        metadata(os.path.join(directory, "Cargo.toml"))
    package = packages[directory]
    paths.update(os.path.join(directory, name) for name in ("src", "build.rs"))
    paths.update(target["src_path"] for target in package["targets"]
                 if "custom-build" in target["kind"])
    for dependency in package["dependencies"]:
        if dependency.get("path") and dependency.get("kind") != "dev":
            pending.append(os.path.join(dependency["path"], "Cargo.toml"))
for workspace in roots:
    paths.update(os.path.join(workspace, name)
                 for name in ("Cargo.toml", "Cargo.lock", ".cargo", "rust-toolchain.toml"))
real_root = os.path.realpath(root)
listed = sorted(os.path.relpath(os.path.realpath(p), real_root) for p in paths)
for path in listed:
    if not any(path.startswith(crate + os.sep) for crate in listed):
        print(path)
PY
  printf '%s\n' "scripts/$(basename "$0")" "$FIX_DUPES" "$FIX_ALGEBRA" "$LAKE_BUILD" proofs
}

if [ "$mode" = inputs ]; then
  list_inputs
  exit 0
fi
PRIMARY_ROOT="$REPO_ROOT"
if common=$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) \
   && [[ "$common" == */.git ]] \
   && [ "$(git -C "${common%/.git}" rev-parse --show-toplevel 2>/dev/null)" = "${common%/.git}" ]; then
  PRIMARY_ROOT="${common%/.git}"
fi
TOOLS_DIR="${LEAN_TOOLS_DIR:-$REPO_ROOT/target/lean-tools}"
if [ -z "${LEAN_TOOLS_DIR:-}" ] && { [ ! -x "$TOOLS_DIR/bin/charon" ] \
   || [ ! -x "$TOOLS_DIR/bin/charon-driver" ] || [ ! -x "$TOOLS_DIR/bin/aeneas" ]; }; then
  TOOLS_DIR="$PRIMARY_ROOT/target/lean-tools"
fi
stamp="$REPO_ROOT/target/charon/verified.sha256"
linked_packages=""
GENERATED_DIR=""
cleanup() {
  if [ -n "$linked_packages" ]; then
    rm -f "$linked_packages"
  fi
  if [ -n "$GENERATED_DIR" ]; then
    rm -rf "$GENERATED_DIR"
  fi
}
trap cleanup EXIT

for tool in charon charon-driver aeneas; do
  if [ ! -x "$TOOLS_DIR/bin/$tool" ]; then
    echo "ERROR: missing $TOOLS_DIR/bin/$tool; run scripts/install-lean-tools.sh"
    exit 1
  fi
done
export PATH="$TOOLS_DIR/bin:$PATH"
LLBC_FILE="$REPO_ROOT/target/charon/gf2_core.llbc"
LLBC_FILE_ALGEBRA="$REPO_ROOT/target/charon/gf2_algebra.llbc"
LLBC_FILE_CODING="$REPO_ROOT/target/charon/gf2_coding.llbc"
GENERATED_DIR="$(mktemp -d)"
cargo_messages="$GENERATED_DIR/charon.jsonl"

gate_commit=
if [ "$mode" = check ] && [ "${JIT_GATE_KEY:-}" = verify-lean ]; then
  gate_commit=$(git -C "$REPO_ROOT" rev-parse HEAD)
fi
inputs=$(list_inputs)
# JIT records the gate verdict against the commit, while extraction reads disk.
check_gate_inputs() {
  if [ -z "$gate_commit" ]; then
    return 0
  fi
  local dirty
  local -a paths
  mapfile -t paths <<< "$inputs"
  dirty=$(
    git --literal-pathspecs -C "$REPO_ROOT" diff --name-only --no-renames "$gate_commit" -- "${paths[@]}" &&
    git --literal-pathspecs -C "$REPO_ROOT" ls-files --others --exclude-standard -- "${paths[@]}"
  ) || return
  if [ -n "$dirty" ]; then
    printf '%s\n' "ERROR: verify-lean inputs differ from $gate_commit:" "$dirty" >&2
    return 1
  fi
}
check_gate_inputs

echo "=== Step 1: Charon extraction (gf2-core) ==="
mkdir -p "$(dirname "$LLBC_FILE")"
rm -f "$LLBC_FILE" "$LLBC_FILE_ALGEBRA" "$LLBC_FILE_CODING"

# Extract gf2-core with gfp/ and gfpn/ transparent; everything else opaque or excluded.
# Using --preset aeneas for Aeneas-compatible output.
#
# Preserve the proof-facing config accessor and scalar default-method path.
# Normal Rust builds retain their associated constant and SIMD hooks.
charon cargo \
  --preset aeneas \
  "--rustc-arg=$LEAN_CFG" \
  --start-from 'gf2_core::gfp' \
  --start-from 'gf2_core::gfpn' \
  --start-from 'gf2_core::gf2m::mul_raw' \
  --opaque 'gf2_core::field' \
  --opaque 'gf2_core::tuning' \
  --opaque 'gf2_core::gf2m::field' \
  --opaque 'gf2_core::gf2m::generation' \
  --opaque 'gf2_core::gf2m::uint_ext' \
  --opaque 'gf2_core::gf2m::thread_safety_tests' \
  --opaque 'gf2_core::gf2m::barrett' \
  --opaque 'gf2_core::gfpn::batch' \
  --opaque 'gf2_core::gfpn::quotient' \
  --opaque 'gf2_core::gfp::simd_ops' \
  --opaque 'gf2_core::gfp::specialized::batch_mul_mersenne31' \
  --opaque 'gf2_core::gfp::specialized::batch_mul_add_mersenne31' \
  --opaque 'gf2_core::gfp::specialized::batch_dot_mersenne31' \
  --opaque 'gf2_core::bitvec' \
  --opaque 'gf2_core::bitslice' \
  --opaque 'gf2_core::matrix' \
  --opaque 'gf2_core::sparse' \
  --opaque 'gf2_core::alg' \
  --opaque 'gf2_core::compute' \
  --opaque 'gf2_core::kernels' \
  --opaque 'gf2_core::primitive_polys' \
  --opaque 'gf2_core::io' \
  --opaque 'gf2_core::macros' \
  --dest-file "$LLBC_FILE" \
  -- "${CORE_CARGO_ARGS[@]}" --message-format=json-render-diagnostics > "$cargo_messages"

if [ ! -f "$LLBC_FILE" ]; then
  echo "ERROR: Charon did not produce $LLBC_FILE"
  exit 1
fi
echo "Charon extraction succeeded: $LLBC_FILE"

echo ""
echo "=== Step 1b: Charon extraction (gf2-algebra) ==="
#
# Extract gf2-algebra::packed::bipedal3 for the D2 bipedal F_3 correctness
# proof (@/issue/f05ffbe1),
# gf2-algebra::packed::packed5 for the D5 F_5 correctness proof (JIT issue
# @/issue/30e98ef1), and
# gf2-algebra::packed::packed7 for the D6 F_7 correctness proof (JIT issue
# @/issue/30e98ef1). The `f5` and
# `f7` features are enabled so the `#[cfg(feature = "f5")]`-gated packed5 and
# `#[cfg(feature = "f7")]`-gated packed7 modules are compiled into the LLBC.
# Everything else in the crate is opaque — the proofs target only the
# inherent {Bipedal3,Packed5,Packed7}::{add,sub,mul,neg}_inherent wrappers.
#
# D6 Path B (user-chosen 2026-05-16, sketch §4.3 / §8): the three packed7
# 64 KiB compile-time LUTs are extracted as opaque external constants via
# `--opaque 'gf2_algebra::packed::packed7::{ADD,SUB,MUL}_LUT'`. The Lean
# proof axiomatises their contents with a source-faithful characterisation
# cross-validated by the exhaustive Rust `test_*_lut_contract_exhaustive`
# tests; `binary_op_word` + the four `*_correct` theorems are proved against
# the production code path. This is the same `--opaque`/axiom mechanism the
# pipeline already uses for the `gf2_core::gfp` instances. The `build_*_lut`
# `const fn` initialisers are *not* extracted (Path A is out of scope).
#
# gf2_core::* is opaque too: the bipedal3 / packed5 / packed7 arithmetic
# does not reach into Fp / FiniteField machinery at runtime, but Charon
# would otherwise transitively extract those trait impls and surface
# operator wrappers whose bodies are opaque to this narrow extraction.
# `--rustc-arg` reaches only gf2-algebra; RUSTFLAGS sets `verify_lean` for the
# gf2-core dependency as well, which removes the trait items the extraction
# cannot translate, as it does for gf2-core's own extraction above.
RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$LEAN_CFG" charon cargo \
  --preset aeneas \
  "--rustc-arg=$LEAN_CFG" \
  --start-from 'gf2_algebra::packed::bipedal3' \
  --start-from 'gf2_algebra::packed::packed5' \
  --start-from 'gf2_algebra::packed::packed7' \
  --start-from 'gf2_algebra::gray::gray_code_iter' \
  --start-from 'gf2_algebra::gray::gray_code_index_to_subset' \
  --opaque 'gf2_algebra::packed::packed7::ADD_LUT' \
  --opaque 'gf2_algebra::packed::packed7::SUB_LUT' \
  --opaque 'gf2_algebra::packed::packed7::MUL_LUT' \
  --opaque 'gf2_kernels_simd::bipedal::packed7::build_add7_lut' \
  --opaque 'gf2_kernels_simd::bipedal::packed7::build_sub7_lut' \
  --opaque 'gf2_kernels_simd::bipedal::packed7::build_mul7_lut' \
  --opaque 'gf2_algebra::permanent::bipedal3' \
  --opaque 'gf2_algebra::permanent::bipedal3_multiword' \
  --opaque 'gf2_algebra::permanent::ryser' \
  --opaque 'gf2_algebra::permanent::reference' \
  --opaque 'gf2_algebra::permanent::parallel_bipedal3' \
  --opaque 'gf2_algebra::packed::scalar' \
  --opaque 'gf2_algebra::test_support' \
  --opaque 'gf2_core::gfp' \
  --opaque 'gf2_core::gfpn' \
  --opaque 'gf2_core::field' \
  --opaque 'gf2_core::tuning' \
  --opaque 'gf2_core::gf2m' \
  --opaque 'gf2_core::bitvec' \
  --opaque 'gf2_core::bitslice' \
  --opaque 'gf2_core::matrix' \
  --opaque 'gf2_core::sparse' \
  --opaque 'gf2_core::alg' \
  --opaque 'gf2_core::compute' \
  --opaque 'gf2_core::kernels' \
  --opaque 'gf2_core::primitive_polys' \
  --opaque 'gf2_core::io' \
  --opaque 'gf2_core::macros' \
  --dest-file "$LLBC_FILE_ALGEBRA" \
  -- "${ALGEBRA_CARGO_ARGS[@]}" --message-format=json-render-diagnostics >> "$cargo_messages"

if [ ! -f "$LLBC_FILE_ALGEBRA" ]; then
  echo "ERROR: Charon did not produce $LLBC_FILE_ALGEBRA"
  exit 1
fi
echo "Charon extraction succeeded: $LLBC_FILE_ALGEBRA"

echo ""
echo "=== Step 1c: Charon extraction (gf2-coding) ==="
# Extract the BCH witnessed run for the O-6 minimum-distance proof
# (@/issue/501cf341). The start set's closure stays inside
# gf2_coding::bch::spec, core and alloc, so no --opaque list and no
# verify_lean cfg are needed. --lib keeps Charon off the crate's binaries.
charon cargo \
  --preset aeneas \
  --start-from 'gf2_coding::bch::spec::witness_longest_run' \
  --dest-file "$LLBC_FILE_CODING" \
  -- "${CODING_CARGO_ARGS[@]}" --message-format=json-render-diagnostics >> "$cargo_messages"

if [ ! -f "$LLBC_FILE_CODING" ]; then
  echo "ERROR: Charon did not produce $LLBC_FILE_CODING"
  exit 1
fi
echo "Charon extraction succeeded: $LLBC_FILE_CODING"

# Cargo's top-level dep-info also includes transitive sources. Use the artifact
# messages to locate the three files for these builds.
python3 - "$REPO_ROOT" "$inputs" "$cargo_messages" <<'PY'
import json
import re
import sys
from pathlib import Path

root = Path(sys.argv[1]).resolve()
inputs = [(root / path).resolve() for path in sys.argv[2].splitlines()]
expected = {"libgf2_core.rlib", "libgf2_algebra.rlib", "libgf2_coding.rlib"}
with open(sys.argv[3]) as messages:
    for line in messages:
        if not line.startswith("{"):
            print(line, end="")
            continue
        message = json.loads(line)
        if message["reason"] != "compiler-artifact":
            continue
        for filename in message["filenames"]:
            artifact = Path(filename)
            if artifact.name not in expected:
                continue
            expected.remove(artifact.name)
            dep_info = artifact.with_suffix(".d")
            _, separator, dependencies = dep_info.read_text().partition(": ")
            if not separator:
                sys.exit(f"ERROR: invalid Cargo dep-info in {dep_info}")
            for entry in re.findall(r"(?:\\.|[^\s\\])+", dependencies.replace("\\\n", "")):
                path = (root / entry.replace(r"\ ", " ")).resolve()
                if path.is_relative_to(root) and not any(path.is_relative_to(p) for p in inputs):
                    sys.exit(f"ERROR: {path} in {dep_info} is outside --inputs")
if expected:
    sys.exit(f"ERROR: missing Cargo artifacts for dep-info: {', '.join(sorted(expected))}")
PY

stamp_key() {
  local tool bin sum lean_bins=()
  for tool in lean lake; do
    if bin=$(cd "$PROOFS_DIR" && realpath -e "$(type -P "$tool")" 2>/dev/null); then
      lean_bins+=("$bin")
    fi
    if bin=$(cd "$PROOFS_DIR" && elan which "$tool" 2>/dev/null) && [ -f "$bin" ]; then
      lean_bins+=("$bin")
    fi
  done
  # The comparison reads HEAD as well as the working tree.
  sum=$({
    sha256sum --zero -- "$LLBC_FILE" "$LLBC_FILE_ALGEBRA" "$LLBC_FILE_CODING" \
      "$REPO_ROOT/scripts/$(basename "$0")" \
      "$REPO_ROOT/$FIX_DUPES" "$REPO_ROOT/$FIX_ALGEBRA" "$REPO_ROOT/$LAKE_BUILD" \
      "$TOOLS_DIR/bin/"{charon,charon-driver,aeneas} "${lean_bins[@]}" &&
    git -C "$REPO_ROOT" ls-tree -rz --full-tree HEAD -- proofs/ &&
    find -L "$PROOFS_DIR" -path "$PROOFS_DIR/.lake" -prune -o -type f -print0 |
      LC_ALL=C sort -z | xargs -0r sha256sum --zero --
  } | sha256sum) || return
  printf '%s\n' "${sum%% *}"
}

if [ "$mode" = check ]; then
  checksum=$(stamp_key)
  if [ -f "$stamp" ] && [ "$(< "$stamp")" = "$checksum" ]; then
    check_gate_inputs
    echo "Skipping Aeneas and lake because the inputs equal the last passing check."
    exit 0
  fi
  rm -f "$stamp"
fi

# Generate into empty directories: a failed translator must not reuse committed output.
echo ""
echo "=== Step 2: Aeneas translation (gf2-core) ==="
LEAN_DIR="$GENERATED_DIR/Gf2Core"
mkdir -p "$LEAN_DIR"

# Aeneas may exit 1 when it generates partial files for functions it cannot
# fully translate (currently Debug::fmt implementations).
# We capture the exit code and verify output files were generated.
AENEAS_EXIT=0
aeneas \
  -backend lean \
  -dest "$LEAN_DIR" \
  -split-files \
  "$LLBC_FILE" || AENEAS_EXIT=$?

# Verify that the key output files were actually generated.
MISSING=0
for f in Types.lean Funs.lean FunsExternal_Template.lean TypesExternal_Template.lean; do
  if [ ! -f "$LEAN_DIR/$f" ]; then
    echo "ERROR: Aeneas did not produce $LEAN_DIR/$f"
    MISSING=1
  fi
done
if [ "$MISSING" -eq 1 ]; then
  echo "ERROR: Aeneas failed to generate required files (exit code $AENEAS_EXIT)"
  exit 1
fi
if [ "$AENEAS_EXIT" -ne 0 ]; then
  echo "WARNING: Aeneas exited with code $AENEAS_EXIT (partial files generated — some function bodies are opaque)"
fi
echo "Aeneas translation completed"

echo ""
echo "=== Step 3: Post-processing ==="
# Workaround: Aeneas generates duplicate field names in the FiniteField struct
# when a trait has bounds on multiple associated types (Self, Characteristic, Wide).
# See proofs/WORKAROUNDS.md for details.
python3 "$REPO_ROOT/$FIX_DUPES" "$LEAN_DIR/Types.lean" "$LEAN_DIR/Funs.lean"

cp "$LEAN_DIR/TypesExternal_Template.lean" "$LEAN_DIR/TypesExternal.lean"

# Preserve the concrete external models maintained with the proofs.
cp "$PROOFS_DIR/Gf2Core/FunsExternal.lean" "$LEAN_DIR/FunsExternal.lean"

echo "Post-processing done"

echo ""
echo "=== Step 2b: Aeneas translation (gf2-algebra) ==="
LEAN_DIR_ALGEBRA="$GENERATED_DIR/Gf2Algebra"
mkdir -p "$LEAN_DIR_ALGEBRA"

AENEAS_EXIT_ALGEBRA=0
aeneas \
  -backend lean \
  -dest "$LEAN_DIR_ALGEBRA" \
  -split-files \
  "$LLBC_FILE_ALGEBRA" || AENEAS_EXIT_ALGEBRA=$?

MISSING_ALGEBRA=0
for f in Types.lean Funs.lean FunsExternal_Template.lean TypesExternal_Template.lean; do
  if [ ! -f "$LEAN_DIR_ALGEBRA/$f" ]; then
    echo "ERROR: Aeneas did not produce $LEAN_DIR_ALGEBRA/$f"
    MISSING_ALGEBRA=1
  fi
done
if [ "$MISSING_ALGEBRA" -eq 1 ]; then
  echo "ERROR: Aeneas failed to generate gf2-algebra files (exit code $AENEAS_EXIT_ALGEBRA)"
  exit 1
fi
if [ "$AENEAS_EXIT_ALGEBRA" -ne 0 ]; then
  echo "WARNING: Aeneas exited with code $AENEAS_EXIT_ALGEBRA on gf2-algebra (partial files generated — Debug::fmt impls are opaque)"
fi
echo "Aeneas translation (gf2-algebra) completed"

echo ""
echo "=== Step 3b: Post-processing (gf2-algebra) ==="
# Same duplicate-field workaround as gf2-core. The Aeneas extraction of
# gf2-algebra transitively pulls in the FiniteField trait declaration,
# which has the multi-associated-type field-name collisions
# fix-aeneas-dupes.py resolves.
python3 "$REPO_ROOT/$FIX_DUPES" \
  "$LEAN_DIR_ALGEBRA/Types.lean" "$LEAN_DIR_ALGEBRA/Funs.lean"

# Replace the transitively-extracted but unresolvable gf2_core::gfp::Fp
# operator wrappers with axioms. The bipedal3 V1 proofs never project
# these instances; axiomatising them eliminates `Unknown constant` errors
# on the imports. The ordinary FiniteField dictionary remains generated.
# See the script's docstring for the full reasoning.
python3 "$REPO_ROOT/$FIX_ALGEBRA" "$LEAN_DIR_ALGEBRA/Funs.lean"

# Algebra external declarations have no hand-maintained definitions.
if [ -f "$LEAN_DIR_ALGEBRA/TypesExternal_Template.lean" ]; then
  cp "$LEAN_DIR_ALGEBRA/TypesExternal_Template.lean" "$LEAN_DIR_ALGEBRA/TypesExternal.lean"
fi
cp "$LEAN_DIR_ALGEBRA/FunsExternal_Template.lean" "$LEAN_DIR_ALGEBRA/FunsExternal.lean"
echo "Post-processing (gf2-algebra) done"

echo ""
echo "=== Step 2c: Aeneas translation (gf2-coding) ==="
LEAN_DIR_CODING="$GENERATED_DIR/Gf2Coding"
mkdir -p "$LEAN_DIR_CODING"

# The extracted function reaches no external declaration, so Aeneas writes no
# external templates and the translation must succeed outright.
aeneas \
  -backend lean \
  -dest "$LEAN_DIR_CODING" \
  -split-files \
  "$LLBC_FILE_CODING"

for f in Types.lean Funs.lean; do
  if [ ! -f "$LEAN_DIR_CODING/$f" ]; then
    echo "ERROR: Aeneas did not produce $LEAN_DIR_CODING/$f"
    exit 1
  fi
done
echo "Aeneas translation (gf2-coding) completed"

# The extraction cites source files, not lines: drop the `, lines A:B-C:D` spans
# Aeneas writes into `Source:` docstring lines, so a line shift is no change.
sed -E -i "/Source: '/s/', lines [0-9]+:[0-9]+-[0-9]+:[0-9]+/'/g" \
  "$LEAN_DIR/"*.lean "$LEAN_DIR_ALGEBRA/"*.lean "$LEAN_DIR_CODING/"*.lean

echo ""
if [ "$mode" = regenerate ]; then
  # Publish only after every translation and post-processing have succeeded.
  cp "$LEAN_DIR/"*.lean "$PROOFS_DIR/Gf2Core/"
  cp "$LEAN_DIR_ALGEBRA/"*.lean "$PROOFS_DIR/Gf2Algebra/"
  mkdir -p "$PROOFS_DIR/Gf2Coding"
  cp "$LEAN_DIR_CODING/"*.lean "$PROOFS_DIR/Gf2Coding/"
else
  stale=()
  modified=()
  for generated in "$LEAN_DIR/"*.lean "$LEAN_DIR_ALGEBRA/"*.lean "$LEAN_DIR_CODING/"*.lean; do
    path="proofs/${generated#"$GENERATED_DIR/"}"
    if ! git -C "$REPO_ROOT" show "HEAD:$path" > "$GENERATED_DIR/committed" 2>/dev/null \
       || ! cmp -s "$generated" "$GENERATED_DIR/committed"; then
      stale+=("$path")
    elif ! cmp -s "$generated" "$REPO_ROOT/$path"; then
      modified+=("$path")
    fi
  done
  if [ "${#stale[@]}" -gt 0 ]; then
    printf '%s\n' 'ERROR: Committed Lean extraction differs from regeneration:' "${stale[@]}" \
      'Run ./scripts/verify-lean.sh --regenerate and commit the updated files.' >&2
  fi
  if [ "${#modified[@]}" -gt 0 ]; then
    printf '%s\n' 'ERROR: Working-tree Lean extraction differs from the committed files:' "${modified[@]}" >&2
  fi
  if [ "${#stale[@]}" -gt 0 ] || [ "${#modified[@]}" -gt 0 ]; then
    exit 1
  fi
fi

echo "=== Step 4: Lake build ==="
packages="$PROOFS_DIR/.lake/packages"
primary_proofs="$PRIMARY_ROOT/proofs"
if [ "$PRIMARY_ROOT" != "$REPO_ROOT" ] && [ -d "$primary_proofs/.lake/packages" ] \
   && [ ! -e "$packages" ] && [ ! -L "$packages" ] \
   && cmp -s "$PROOFS_DIR/lake-manifest.json" "$primary_proofs/lake-manifest.json" \
   && cmp -s "$PROOFS_DIR/lean-toolchain" "$primary_proofs/lean-toolchain"; then
  # Lake builds through the link write into the primary checkout's package directories.
  mkdir -p "$PROOFS_DIR/.lake"
  ln -sT "$primary_proofs/.lake/packages" "$packages"
  linked_packages="$packages"
fi
# The pinned Lake dependency is the same revision used by install-lean-tools.sh.
"$REPO_ROOT/$LAKE_BUILD"

if [ "$mode" = check ]; then
  final_checksum=$(stamp_key) || final_checksum=
  check_gate_inputs
  if [ "$final_checksum" = "$checksum" ]; then
    printf '%s\n' "$checksum" > "$stamp"
  else
    echo "Inputs changed during the check."
  fi
fi
echo ""
echo "=== All steps passed ==="
