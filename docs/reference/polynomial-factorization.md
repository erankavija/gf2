# Complete polynomial factorization protocol

A cell compares one full call to `gf2_core::field::factor` against FLINT on
the same input distribution and a single physical core. The result includes
the leading unit and all distinct monic irreducibles with their positive
multiplicities in canonical order. This protocol specifies the workload and
measurement boundary. It carries no timings.

## Corpus

Cross the following fields, input degrees and families in the order shown.

| Axis | Values |
|---|---|
| Coefficient field | GF(2^8), GF(2^16), GF(2^32), GF(7), GF(65537), GF(2147483647) |
| Polynomial degree `n` | 16, 64, 256, 512 |
| Family | Dense, equal degree, repeated |

Use `PrimitivePolynomialDatabase::standard(m)` for binary fields, retaining
the explicit leading bit in the defining modulus. For each cell start four
independent SplitMix64 streams at seeds `0x12a3c31200000000` through
`0x12a3c31200000003`, one per input. Draw coefficients in ascending degree
and canonical prime coordinate order. For each coordinate in characteristic
`p`, discard words less than `2^64 mod p` and reduce the first accepted word
modulo `p`. Construct monic candidates by drawing only the lower coefficients.
Draw fresh candidates from the same stream until each requested irreducible
passes `prove_irreducible` and differs from the preceding factors of this input.

* **Dense** uses a monic candidate of degree `n` without rejection.
* **Equal degree** multiplies `n/4` distinct monic quartic irreducibles.
* **Repeated** draws three distinct monic linears and raises them to powers
  2, 3 and 4 in order. In characteristic seven include a fourth distinct
  linear to power seven. Fill the remaining degree with distinct irreducibles
  of multiplicity one, first one cubic if the remainder is odd, then quartics.
  Draw the leading unit last, rejecting zero and one.

Generate once outside timing. Give each implementation identical polynomials
as `n+1` consecutive coefficients, each a sequence of little-endian `u64`
prime coordinates as in `FieldIdentity::write_prime_coords`. Record the
field presentation, input seeds and family with the corpus. Separately run
untimed dense checks at degrees 63 and 65.

## Implementations

Use the repository toolchain and release profile. The public `factor` call
uses seed zero, independent of input generation. Compare `Fp` for prime fields
and all applicable binary representations, including `Gf2mField_` over `u64`
and `u128` with and without tables where available, `Gf2mWide` and `Gf256`.
Keep the same defining polynomial for every representation.

Check the library and build the native release artifact from the repository root.

```sh
cargo nextest run -p gf2-core --cargo-profile ci-test --profile ci --test poly_factor --features parallel
RUSTFLAGS="-C target-cpu=native" cargo build --release -p gf2-core
```

For FLINT use the [dense reference build recipes](../../experiments/gfpn-compare/README.md#dense-reference-builds-and-verification)
for the source checksum and system, native and native-LTO configurations.
Reuse matching installed libraries or stage builds in a separate external
root. Compile C callers with `cc -O3 -march=native -DNDEBUG`, the selected
prefix's include and library directories, and `-lflint -lmpfr -lgmp -lm -lpthread`.
Record resolved shared libraries, compiler flags and versions.

| Coefficients | FLINT prefix | Context |
|---|---|---|
| Prime | `nmod_poly` | Prime modulus |
| Binary extension | `fq_nmod_poly` | `fq_nmod_ctx_init_modulus` |
| Binary extension of degree 8 or 16 | `fq_zech_poly` | `fq_zech_ctx_init_modulus_check` |

For each prefix run the complete `_factor`, `_factor_with_cantor_zassenhaus`,
`_factor_with_kaltofen_shoup` and `_factor_with_berlekamp` entry points,
including unit recovery. Record the library's random-state policy where
the entry point takes no seed. Include any other applicable faster
configuration in the comparison. Report unsupported and failed cases.

## Validation and timing

Verify unit, monicity, positive multiplicity, irreducibility, absence of
duplicates and exact reconstruction outside timing. Compare canonical results
across callers for every input. An invalid result excludes that configuration
and remains visible in the report.

Use the [benchmark window](../how-to/reproduce-performance-evidence.md#schedule-a-measurement)
with a single CPU in `GF2_CCX1_CPUS`, one library thread per implementation
and the same host and instruction set. Record CPU affinity, clock policy and
the effective thread counts. Cycle through all four prepared inputs in seed
order. Include normalization, decomposition, sorting by degree then
lexicographic prime coordinates in ascending coefficient order, consumption
through an optimization barrier, and result destruction. Exclude input
import, context creation, checks and output serialization.

Warm each configuration for at least two full cycles and 250 ms. Measure
nine batches per configuration, each consisting of complete cycles lasting
at least 250 ms in total. Order configurations by their recorded name, rotating
the first position forward one per round. Divide elapsed time by completed
factorizations within each batch. Report the median and interquartile range
(third and seventh sorted samples) per configuration. For each cell report
the fastest conforming configuration on each side and the ratio
`FLINT median / gf2 median`. A value above one favors gf2.

Keep the bounded runs and their timeouts in one external append-only execution
log with executable digests, configuration, seeds and observed host facts
under `@/inv/campaign-evidence`. Retain all comparisons including losses.
