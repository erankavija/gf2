# Run and extend the Lean 4 proofs

`scripts/verify-lean.sh` translates selected `gf2-core`, `gf2-algebra` and
`gf2-coding` functions into Lean 4 with Charon and Aeneas (`@/citation/HoProtzenko2022`; the
pinned pair is `@/citation/AeneasVerif2026`). Hand-written theorems under
`proofs/` state specifications over the translated definitions. The extraction
scope is the `--start-from` and `--opaque` flag list of the script's Charon
invocations, one per translated crate.

## Trust base

A theorem about an extracted function holds for the Rust source only if Charon
and Aeneas translate that source faithfully: the Lean definition in
`Funs.lean` computes what the compiled Rust function computes, including panics
as `fail` and integer overflow as `fail`. Neither tool is verified, so this
translation-fidelity assumption is the pipeline's foundation. It covers every
obligation that has an extracted anchor.

The assumption covers the extracted definitions and the Rust semantics Aeneas
models. It excludes:

- code that extraction does not see, such as items under
  `#[cfg(not(verify_lean))]` and `--opaque` modules. Their theorems state a
  Lean model and cite a refinement anchor, a Rust test that decides the same
  statement on the production path (see the last section);
- standard-library calls Aeneas cannot translate, which appear as `axiom`s in
  `FunsExternal.lean`;
- the correctness of the compiler, the hardware and Lean itself.

Generated Lean contains no `sorry`.

## Install the toolchain

- Lean and Mathlib: [elan](https://github.com/leanprover/elan) selects the
  toolchain in `proofs/lean-toolchain`; `proofs/lakefile.lean` pins Mathlib.
- Charon and Aeneas: initialize an [opam](https://opam.ocaml.org/) switch
  using the OCaml version selected by the `lean-verify` job in
  `.github/workflows/ci.yml`, then run:

  ```bash
  ./scripts/install-lean-tools.sh
  ```

  The installer reads Aeneas's commit from `proofs/lakefile.lean`, reads
  Charon's revision from that checkout's `charon-pin`, and installs Charon's
  required Rust nightly. Both tools build from unmodified upstream sources.
  The installer writes to the current checkout's `target/lean-tools` by default
  and uses the selected opam switch and its upstream package constraints.
  Both scripts honor `LEAN_TOOLS_DIR` to select another directory.
  With the default, verification uses the current checkout's tools when all
  binaries are present and executable, and falls back to the primary checkout's
  tools otherwise.
- The Aeneas Lean library is a pinned Git dependency in `proofs/lakefile.lean`.
  Lake fetches it automatically. When a linked worktree has no local
  `proofs/.lake/packages` and both `lake-manifest.json` and `lean-toolchain`
  match the primary checkout, verification can temporarily link the primary
  checkout's packages. Lake writes package build outputs through that link.

## Build the committed proofs

Building needs only Lean, Mathlib and the Aeneas Lean library:

```bash
cd proofs && lake build
```

The `lake-build` quality gate runs `./scripts/lake-build-strict.sh`, which also
fails on a `declaration uses 'sorry'` warning in `proofs/Gf2Core/Proofs/`,
`proofs/Gf2Algebra/Proofs/` or `proofs/Gf2Coding/Proofs/`. The default targets are the
`Gf2Core`, `Gf2Algebra` and `Gf2Coding` libraries, so a proof module is checked only when
its library root (`proofs/Gf2Core.lean`, `proofs/Gf2Algebra.lean` or
`proofs/Gf2Coding.lean`) imports it.

## Regenerate the extraction

Run the pipeline after changing Rust code that extraction reaches:

```bash
./scripts/verify-lean.sh --regenerate
git add proofs/Gf2Core/ proofs/Gf2Algebra/ proofs/Gf2Coding/
```

The script runs Charon into `target/charon/` and Aeneas into fresh temporary
directories, applies `scripts/fix-aeneas-dupes.py` and
`scripts/fix-aeneas-gf2algebra.py`, then publishes the generated files to
`proofs/Gf2Core/`, `proofs/Gf2Algebra/` and `proofs/Gf2Coding/` and runs the strict Lake
build.
Missing extraction output fails the run instead of reusing committed files. [`proofs/WORKAROUNDS.md`](../../proofs/WORKAROUNDS.md) and the
scripts' docstrings state why each pass exists. The `gf2-core` and `gf2-algebra` runs compile
with `--cfg verify_lean`, so items under `#[cfg(not(verify_lean))]` are absent from their
extraction; the `gf2-coding` run reaches no such item and compiles without it.

| File in `proofs/Gf2Core/`, `proofs/Gf2Algebra/`, `proofs/Gf2Coding/` | Owner |
|---|---|
| `proofs/<translated-crate>/Types.lean`, `proofs/<translated-crate>/Funs.lean`, `*_Template.lean`, `proofs/<translated-crate>/TypesExternal.lean` | Regenerated on every run |
| `proofs/Gf2Algebra/FunsExternal.lean` | Copied from its template on every run |
| `proofs/Gf2Core/FunsExternal.lean` | Hand-maintained; preserved during regeneration |
| `Proofs/*.lean` | Hand-written |

Run `./scripts/verify-lean.sh` after committing the updated files. The check
compares every generated Lean file with the commit and runs the strict Lake
build. Hosted CI uses the same command.

## Add a proof for an extracted function

1. Bring the function into scope. Its module must lie under a `--start-from`
   path and outside every `--opaque` path of the matching Charon invocation in
   `scripts/verify-lean.sh`. An `--opaque` module hides its submodules, which is
   why `gf2_core::gf2m` is made opaque submodule by submodule to keep
   `gf2_core::gf2m::mul_raw` translated.
2. Regenerate and find the definition in `proofs/<translated-crate>/Funs.lean`. Its doc comment names the
   Rust path; its Lean name is the crate-relative module path inside namespace
   `gf2_core`, `gf2_algebra` or `gf2_coding`, and it returns `Result`, with a panic mapped to
   `fail`. `gf2_core::gf2m::mul_raw::gf2m_add_raw` translates to:

   ```lean
   def gf2m.mul_raw.gf2m_add_raw
     (a : Std.U64) (b : Std.U64) : Result Std.U64 := do
     ok (a ^^^ b)
   ```

3. State the theorem in a new file under `Proofs/` as success plus a property
   of the result. `proofs/Gf2Core/Proofs/Gf2mAddition.lean` proves:

   ```lean
   theorem gf2m_add_raw_correct (a b : Std.U64) :
       ∃ r, gf2m.mul_raw.gf2m_add_raw a b = ok r ∧
         r.val = add_raw_spec a.val b.val := by
     unfold gf2m.mul_raw.gf2m_add_raw
     refine ⟨_, rfl, ?_⟩
     simp [add_raw_spec, UScalar.val_xor]
   ```

   A function that calls other extracted functions is proved with Aeneas's
   `step` tactic over `@[step]` lemmas for its callees, as in
   `../../proofs/Gf2Core/Proofs/Progress.lean`, `../../proofs/Gf2Core/Proofs/ExtProgress.lean` and `../../proofs/Gf2Core/Proofs/Gf2mProgress.lean`. A translated
   loop is proved with a termination measure and an invariant, as
   `gf2m_mul_raw_loop_progress` in `../../proofs/Gf2Core/Proofs/Gf2mProgress.lean` does.
4. Import the module from its library root: `proofs/Gf2Core.lean`, `proofs/Gf2Algebra.lean`
   or `proofs/Gf2Coding.lean`.
5. A standard-library call that Aeneas cannot translate appears as an `axiom`
   in `../../proofs/Gf2Core/FunsExternal.lean`, and the proof trusts it. To prove through the call,
   replace the axiom with a definition in `proofs/Gf2Core/FunsExternal.lean`;
   `proofs/Gf2Algebra/FunsExternal.lean` is regenerated and keeps its axioms.
6. Run `./scripts/lake-build-strict.sh` and commit the proof with the
   regenerated files.

## Prove an identity on code the extraction does not see

`scripts/verify-lean.sh` compiles some routes out under `cfg(verify_lean)` or
marks their modules opaque. A proof about such a route states its theorems
about a Lean model and names, in each theorem's doc comment, a refinement
anchor: a Rust test that decides the same statement on the production path.
Each module's header states its binding mode and axiom footprint.

| Module | Coverage | Binding mode |
|---|---|---|
| `../../proofs/Gf2Core/Proofs/PanelProduct.lean` | The panel product of `gf2_core::field::panel_gemm`: Karatsuba recombination at every relative degree, evaluation and interpolation at `2d - 2` distinct points and infinity, the fold by a monic modulus, `ConstQuotient` delayed reduction and chunking, and the matrix cell identity | Model plus refinement over the `QuotientReduction` model, for any field and monic modulus |
| `../../proofs/Gf2Core/Proofs/BchDistanceBound.lean`, `../../proofs/Gf2Coding/Proofs/BchWitnessRun.lean` | The classical BCH bound: every nonzero multiple of the generator of degree below `n` has weight at least the reported bound of `BchDistanceBound::minimum_distance_lower_bound`, also on the systematic encoder's user words | Model plus refinement over the BCH generator and encoder models, with direct extraction of `witness_longest_run`, the function that computes the bound |
| `../../proofs/Gf2Core/Proofs/ProductSumReduction.lean` | `Fp::reduce_product_sum_wide` in Montgomery and canonical storage, and the portable integer kernel’s per-cell reduction in `gf2_core::gfp::block_gemm` | Direct extraction for `reduce_product_sum_wide` and a ℕ-level model over the extracted `redc` for the integer kernel |

Route selection, data movement over strided views and machine accumulator
bounds are outside the listed modules; tests cover them.
