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

Build the native release driver from the repository root.

```sh
cargo nextest run -p gf2-core --cargo-profile ci-test --profile ci --test poly_factor --features parallel
RUSTFLAGS="-C target-cpu=native" cargo build --release -p poly-factor-compare
```

For FLINT use the [dense reference build recipes](../../experiments/gfpn-compare/README.md#dense-reference-builds-and-verification)
for the source checksum and system, native and native-LTO configurations.
Reuse matching installed libraries or stage builds in a separate external
root. Compile C callers with `cc -O3 -march=native -DNDEBUG`, the selected
prefix's include and library directories, and `-lflint -lmpfr -lgmp -lm -lpthread`.
The [client build](../../experiments/poly-factor-compare/build-flint.sh)
takes the staged reference root containing the two native prefixes and a
new directory for the clients, which it creates. It refuses an existing
directory, so the clients an execution log names stay intact. Rebuild after a
change to the [client source](../../experiments/poly-factor-compare/flint.c).
It finds system FLINT with `pkg-config`. Use a
little-endian Linux host with FLINT 3.6.0. The driver checks the resolved
FLINT library against the selected prefix on each invocation.

```sh
experiments/poly-factor-compare/build-flint.sh "$GF2_EXT_ROOT/47c1538f" "$CLIENT_DIR"
target/release/poly-factor-compare '2^8' 16 repeated "$CLIENT_DIR"
```

The example verifies one cell and reports no times. Use a field argument
of the form `2^m` for binary extensions or a decimal prime for prime fields,
then a degree and the family `dense`, `equal` or `repeated`. Degrees 63 and 65
accept only untimed dense checks. Each gf2 worker verifies reconstruction,
irreducibility and ordering. The driver compares full canonical output bytes
from every worker, including FLINT, with a verified gf2 result.
The printed digest identifies that output.

| Coefficients | FLINT prefix | Context |
|---|---|---|
| Prime | `nmod_poly` | Prime modulus |
| Binary extension | `fq_nmod_poly` | `fq_nmod_ctx_init_modulus` |
| Binary extension of degree 8 or 16 | `fq_zech_poly` | `fq_zech_ctx_init_modulus_check` |

For each prefix run the complete `_factor`, `_factor_with_cantor_zassenhaus`,
`_factor_with_kaltofen_shoup` and `_factor_with_berlekamp` entry points,
including unit recovery. FLINT 3.6.0 initializes random state internally
with `flint_rand_init`. The full entry points take no caller seed. Include
any other applicable faster configuration in the comparison. Report
unsupported and failed cases.

## Validation and timing

Verify unit, monicity, positive multiplicity, irreducibility, absence of
duplicates and exact reconstruction outside timing. Compare canonical results
across callers for every input. An invalid result excludes that configuration
and remains visible in the report.

Arrange a [quiet host with a fixed clock](../how-to/reproduce-performance-evidence.md#prepare-the-host).
Timing requires an affinity of exactly one CPU, which `bench-pin.sh` sets from
`GF2_CCX1_CPUS`. Use one library thread per implementation
and the same host and instruction set. Record CPU affinity, clock policy and
the effective thread counts. Cycle through all four prepared inputs in seed
order. Include normalization, decomposition, sorting by degree then
lexicographic prime coordinates in ascending coefficient order, consumption
through an optimization barrier, and result destruction. Exclude input
import, context creation, checks and output serialization.

Each batch uses a fresh process. Warm it for at least two full cycles and
250 ms before starting the timer. A batch consists of complete cycles lasting
at least 250 ms in total. Measure nine batches, one per round, for each
configuration outside the [one-round rule](#one-round-rule).
Order configurations by their recorded name, rotating
the first position forward one per round. Divide elapsed time by completed
factorizations within each batch. Report the median and interquartile range
(third and seventh sorted samples) per nine-round configuration. For each cell
report the fastest conforming nine-round configuration on each side and the
ratio `FLINT median / gf2 median`. A value above one favors gf2.

### One-round rule

A configuration whose verified single call exceeds 20 times the cell's fastest
verified single call runs one round. A ratio of exactly 20 keeps nine.
The single call is the mean over the verification calls of the same invocation,
one per input. The worker times each call from the prepared input to the sorted
result, excluding process start, import, result destruction and output.

Two configurations run nine rounds at any ratio: the cell's fastest FLINT
configuration by single call, and gf2's default route. The default route is
the representation a caller gets without selecting one, `Fp` for prime fields
and `Gf2mField` for binary fields, which stores `u64` words without tables.
The report lists an exempted configuration above the ratio as a finding.

The log records for every verified configuration the single-call time, the
ratio, the exemption that applied, the rounds this invocation's test selected
and the rounds required. The rounds required are the most that any invocation
with the same run identity selected. A resumed run whose test differs therefore
keeps every logged sample and only adds rounds. The report prints the rounds
of each configuration and labels a one-round configuration, which has a single
time and no quartiles. If that time is below the fastest median of its side,
the report states the contradiction and the comparison is incomplete. Repeating
the invocation applies the test again.

### Run cells

Append `--window "$LOG" "$MAX_BATCHES"` to the driver arguments to time one
cell. Field, degree and family select it, so the loop lists select the cells
of a campaign. This command covers the timed grid on CPU 8:

```sh
export GF2_CCX1_CPUS=8
PIN=$(python3 "$(git ls-files -- ':(glob)**/repository_files.py')" file bench-pin.sh)
MAX_BATCHES=1000
for field in '2^8' '2^16' '2^32' 7 65537 2147483647; do
    for degree in 16 64 256 512; do
        for family in dense equal repeated; do
            "$PIN" target/release/poly-factor-compare "$field" "$degree" "$family" \
                "$CLIENT_DIR" --window "$LOG" "$MAX_BATCHES" ||
                echo "incomplete: $field $degree $family" >&2
        done
    done
done
```

Use one external append-only
log across cells. Each invocation verifies the inputs again and attempts
at most the given positive number of new batches. Nine times the number of
configurations suffices for a cell without failures. The shared process runner
bounds each check and batch separately. Resume by repeating the invocation.
Reuse the first successful sample per configuration and round with the same
run identity, which includes the executable digest. Attempt untried batches
before retrying failed batches in order of their last failure, oldest first.
A failed configuration waits until the next invocation. Only complete,
verified series enter the comparison, and the report names every other
configuration as incomplete. The log retains
timeouts and failures, executable and linked library digests, compiler
details, configuration, seeds and observed host facts under
`@/inv/campaign-evidence`. A partial comparison identifies only the fastest
verified configurations. Retain all comparisons including losses.
