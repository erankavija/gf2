# Bit-backend SIMD threshold

Bit operations of `gf2_core::kernels` at 3 to 8 words on the scalar kernels
against the SIMD kernels, the evidence for the structural thresholds of
`select_backend_for_size` (@/issue/06ed1a14): the word operations route to
SIMD from one vector width, and NOT from two.

Each arm runs all 42 cells (six word counts by `xor`, `and`, `or`, `not`,
`popcount`, `and_popcount` and `resolve_xor_sources`) on one kernel family,
whatever the library's routing would select:

- Arm `scalar` measures the scalar kernels. `xor`, `and`, `or`, `not` and
  `popcount` call `kernels::scalar::SCALAR_BACKEND` through the `Backend`
  trait; `and_popcount` and `resolve_xor_sources` call the scalar function
  their `resolve_*` binds under an installed `bit_backend.simd_min_words` of
  `usize::MAX`.
- Arm `simd` measures the detected SIMD kernels: the same five operations call
  the backend `kernels::simd::maybe_simd` returns, and the two resolved
  functions bind the SIMD kernel under an installed threshold of 0.

The direct calls omit the routing compare of `kernels::ops`, so a cell
measures the kernel the routing chooses between. [`compare.sh`](compare.sh)
builds one binary, checks through `check <arm>` that every cell of each arm
runs that arm's kernel, and times the cells on one pinned core with the arms
alternating over eight rounds in ABBA order. `--window` labels the output a
window result, which needs a quiet host the caller arranges; `--dry-run` is a
two-round harness check. It writes a CSV of cells and a Markdown summary, with harness,
configuration, fixture seeds, host, per-cell kernels and commit, outside the
tracked tree.
