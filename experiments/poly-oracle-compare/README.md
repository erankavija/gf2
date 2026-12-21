# Polynomial oracle comparator

The polynomial conformance suite of gf2-core (@/issue/7256339f) checks every
public product, division and evaluation entry point against a test-only
integer oracle, [`poly_oracle.rs`](../../crates/gf2-core/tests/support/poly_oracle.rs),
on the shared inventory in
[`poly_cases.rs`](../../crates/gf2-core/tests/support/poly_cases.rs). This
experiment checks the oracle itself against FLINT `nmod_poly`
(`@/citation/Flint2026`) and NTL `zz_pX` (`@/citation/Shoup2025`) on that
inventory. The test tier needs neither library.

Run `bash experiments/poly-oracle-compare/run.sh <out-dir>` with an output
directory outside the checkout on a host with FLINT, NTL and their
`pkg-config` files. The script builds the fixture binary and the two arms in
[`ext/`](ext/), then

1. `poly-oracle-compare emit` writes `<out-dir>/cases.txt`, the inventory over
   `Fp<65537>`, BabyBear, KoalaBear and `Fp<65521>`;
2. each arm answers it into `flint.txt` and `ntl.txt`;
3. `manifest.txt` records the host, the library versions and the SHA-256
   digests of the fixture, the three executables and the FLINT and NTL shared
   objects they load;
4. `poly-oracle-compare check` writes `summary.md`, one row per field and
   operation with the case count and the agreements of oracle and FLINT,
   oracle and NTL, and FLINT and NTL, lists each disagreeing case on
   standard error and exits non-zero if there is one.

A fixture line is `<id> <p> <op> <vector> <vector>` and an answer line
`<id> <vector>…`, where a vector is its length followed by its entries,
coefficients constant term first:

| `op` | Inputs | Answer |
|---|---|---|
| `mul` | `a`, `b` | `a · b` |
| `divrem` | dividend, divisor | quotient, remainder |
| `eval` | `f`, points | `f` at each point |
| `invser` | `f`, `[k]` | `f^{-1} mod x^k` |
| `interp` | `x`, `y` | the polynomial through the points |

The oracle answers `mul`, `divrem` and `eval` directly. An `invser` answer
agrees when its length is at most `k` and its oracle product with `f` is
`1 mod x^k`; an `interp` answer agrees when it equals the polynomial whose
oracle evaluations gave `y`.
