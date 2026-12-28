# Rust-to-Lean extraction boundaries

The installation uses unmodified upstream Charon and Aeneas. The Aeneas
revision in `proofs/lakefile.lean` is authoritative; its `charon-pin` selects
Charon. `scripts/install-lean-tools.sh` reads both pins and Charon's Rust
nightly requirement. Lean and Mathlib follow the selected Aeneas backend.

## Duplicate trait fields

Aeneas gives identically named fields to bounds on `FiniteField::Self`,
`Characteristic`, and `Wide`. `scripts/fix-aeneas-dupes.py` disambiguates these
fields and their projections with `Characteristic` and `Wide` suffixes.
It does not replace function bodies or synthesize default methods.

## External models

`Gf2Core/FunsExternal.lean` is hand-maintained. It provides concrete definitions
for wrapping negation and checked U128 addition/add-assignment. It models
the default `FiniteField::cardinality_log2_hint` as `ok none`. Aeneas needs
an unfoldable body to construct the recursive extension-field dictionaries.

The `core::marker::PhantomData` operations reached by the derived `Clone`,
`PartialEq` and `Hash` impls of `Fp<P, M>` are concrete models of the pinned
standard library: `clone` returns its argument, `eq` returns `true` and
`hash` returns the hasher state unchanged. Proofs about these impls take the
marker's dictionaries from the parent fields of its `ResourceMarker`
dictionary.

The `CellStore` dictionary in `FiniteField` mentions the opaque `FieldVec`
type, so extension-field proofs depend on its declaration. The core model
returns its argument for `from_vec`, `vec` and `into_vec`. For `vec_mut` it
also returns the identity as the write-back function. The algebra extraction
leaves these operations opaque. Neither set of arithmetic proofs relies on
the external vector operations.

Other external declarations are trusted axioms. They include formatting,
hashing, scalar queries, opaque trait defaults, and batch helpers outside the
proved scalar arithmetic. Aeneas's unsuccessful `Debug::fmt` translations
also appear as external axioms. The generated templates list the current
external signatures. Regeneration preserves the hand-maintained core file
and regenerates the algebra external file from its template.

## Algebra iterator dictionaries

Aeneas emits Rust iterator dictionary fields that its Lean `Iterator` model
does not contain. `scripts/fix-aeneas-gf2algebra.py` keeps the concrete `next`
implementations for `Map` and `Zip`; the remaining modeled fields use
upstream's defaults. These dictionaries introduce no additional axioms.

Packed7Vec arithmetic uses indexed loops, which Aeneas translates without
a mutable-iterator backward function. The postprocessor checks the expected
dictionary shapes and fails on drift.

The same pass retains the explicit allowlist of opaque `Fp` operator
wrappers reached through the `PackedField<Fp<P>>` bound. Their bodies are
outside the algebra extraction. The generated `FiniteField` dictionary and
usable Neg wrapper remain concrete. The packed-element proofs operate on
words and never project the opaque operator wrappers.

## Extraction scope

The Charon invocations in `scripts/verify-lean.sh` define the authoritative
`--start-from` and `--opaque` sets. The core targets include scalar prime and
extension-field arithmetic and the free `gf2m::mul_raw` functions. Runtime
field containers, SIMD dispatch, and unrelated modules stay opaque.

`cfg(verify_lean)` preserves the extraction interface: `ExtConfig` exposes
`NON_RESIDUE()` as a method, and `Fp` uses scalar trait defaults instead of
SIMD hooks. Ordinary Rust builds retain their public associated constant and
runtime dispatch. These extraction-specific Rust branches remain in use.

The quadratic and cubic `order()` proofs use the production checked
multiplications. No proof calls `cardinality_log2_hint` or `order_log2`.
For these two carriers `cfg(verify_lean)` retains the trait defaults for
both probes. Extracting the multiword width calculation would require
external models for integer logarithms, checked powers and mutable vector
iteration. The Rust field laws check both widths against an independent
integer calculation (@/issue/d4914dce).

The algebra arithmetic proofs target the inherent `add`, `sub`, `mul`, and
`neg` wrappers of the packed field elements. The Packed7 lookup tables are
opaque constants with source-faithful characterizations, cross-checked by
the exhaustive Rust LUT contract tests (@/issue/30e98ef1). Their initializers
are outside extraction. The bipedal proof covers `neg`, rather than the
original sketch's `div`, because the production `PackedField` interface
provides `neg` and has no division method (@/issue/f05ffbe1).

The coding extraction starts from the private `witness_longest_run` of
`gf2_coding::bch::spec`, whose closure stays inside that module, `core` and
`alloc`, so it needs no `--opaque` list, no `verify_lean` cfg and no
post-processing beyond the shared span normalisation below, and Aeneas writes no external templates for it. `--lib` keeps
Charon off the crate's binaries, whose crate root does not resolve the
`gf2_coding::` start path. Charon's `--start-from` does not resolve inherent
`impl` items, so the `BchDistanceBound` accessors stay outside the extraction
(@/issue/501cf341).

## Source references

Aeneas writes `Source: '<path>', lines A:B-C:D` into every generated
docstring and has no option to omit the span. `scripts/verify-lean.sh` strips
the spans from all three generated directories, keeping the path, so a line
shift in an extraction input leaves the extraction unchanged. No proof reads
these lines (@/issue/e20b1d27).

## Proof API

The proofs use Aeneas's `step` tactic and `spec_ok`/`bind_ok` laws for its
coinductive `Result`. `Gf2Core/Proofs/ResultSpec.lean` proves that a total
Rust specification yields a return value and an equality to `ok`; failure
and divergence contradict total correctness. Field models use that result
to recover pure operations. It introduces no axiom.

The [formal-verification guide](../docs/how-to/formal-verification.md)
describes installation, regeneration, and the strict hand-written-proof
build gate.
