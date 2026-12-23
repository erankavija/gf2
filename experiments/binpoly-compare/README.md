# Packed GF(2) characteristic and minimal polynomials

This experiment compares `BitMatrix::charpoly` and `BitMatrix::minpoly` against
reference libraries on identical matrices, one worker each (@/issue/8398f25e).
It serves the aspirational comparison of @/issue/ffe41d39. The reference
selection and the excluded configurations come from that issue's qualification.

## Arms

[`arms.tsv`](arms.tsv) is the one list of reference configurations. Each row
gives the arm's name, the operations it offers and its admission. It also
gives the command and, for an excluded configuration, the failure observed
when it was excluded. The references are:

- compressed GAP (`GF2MatrixRep`), via [`ext/gap-arm.sh`](ext/gap-arm.sh) and
  [`ext/binpoly.g`](ext/binpoly.g);
- FLINT `nmod_mat_charpoly` and `nmod_mat_minpoly`;
- NTL `CharPoly` on `mat_zz_p`;
- FFLAS-FFPACK `CharPoly` over `Givaro::Modular` carriers, one row per algorithm
  and carrier, all built from [`ext/binpoly_arm.cpp`](ext/binpoly_arm.cpp).

Only GAP and FLINT compute the matrix minimal polynomial. NTL's `mat_zz_p` has
no minimal polynomial. FFPACK's `MinPoly` annihilates a projected vector, which
can be a proper divisor of the matrix minimal polynomial.

The gf2 arm is `binpoly-compare arm`, built in release mode with gf2-core's
default features.

GAP 4.16.1-1 reports `GAPInfo.Version` as `4.16dev`. `gap-arm.sh version`
prints `gap --version`, `GAPInfo.Version` and the distribution package. The
configuration records that text.

## Inputs and timing

Entry `(i, j)` of the order-`n` fixture is the low bit of SplitMix64 output
`i n + j` from seed 12345 (`gf2_core::rng::splitmix64`). The driver writes the
fixture once per order. Every arm reads the same file and converts it before
its timed call. Each arm times one public call, gf2 from the main thread
outside every Rayon pool, and prints
`<ns> <length> <coefficients>`, coefficients ascending. FFPACK's `CharPoly`
overwrites its input, so its timed call includes the `fassign` into a
preallocated work matrix that preserves the input. FLINT and NTL take their
input as `const`, and GAP's input matrix is immutable. Every arm runs with
`RAYON_NUM_THREADS`, `OMP_NUM_THREADS`, `OPENBLAS_NUM_THREADS`,
`MKL_NUM_THREADS` and `BLIS_NUM_THREADS` set to one.

## Unit

`binpoly-compare run` processes one unit, an operation at one order:

1. At each qualification order (`--qualify`, default 63, 64 and 65), gf2 runs
   first and every configuration of the operation follows, excluded ones
   included. Each call's complete coefficient list is compared with gf2's after
   the arm exits. An eligible configuration is timed only when it matches gf2
   at every qualification order. An excluded configuration is never timed. The
   summary prints its observed outcome beside the recorded failure.
2. At the unit's order, an untimed gf2 call supplies the anchor coefficients.
3. Round 1 times gf2 and every qualified configuration. Later rounds, up to
   `--rounds` (default 5), time gf2 and each reference whose first-round time is
   within `--repeat-within` (default 2) of the fastest reference's. Round `r`
   rotates the arm list left by `r`.
4. Each call runs under `timeout`. The per-call bound is `--qualify-bound-s`
   (default 20) at the qualification orders and `--bound-s` (default 600) at the
   unit's order. Some excluded configurations hang at the qualification orders. The outcome is `match`, `mismatch` (with the first differing
   coefficient), `absent` (executable not staged), `timeout`, `crash` (exit
   status or signal and the last standard-error line) or `invalid` (a reply that
   violates the protocol). Only `match` calls contribute times. Each
   configuration's outcome is recorded rather than dropped.
5. An arm's statistic is the upper median of its matching rounds. The
   denominator is the reference with the smallest median, and the printed ratio
   is gf2's median divided by it.

A unit fails when gf2 fails at any order or in any round. It also fails when no
reference matches gf2 but two references agree with each other.

`--check` runs one round, logs no times and prints outcomes only. Use it to
check correctness. A timed run needs `--mode window` or `--mode indication`.

## Execution log

Each unit appends JSON events to `<out>/execution.jsonl` through
`experiments_common::ExecutionLog`. The output directory also keeps the
fixtures, under `work/`. A `run` event carries the mode (`window` or
`indication`, and `indication` for a check without `--mode`) and the
`RunRecord`. It also carries the configuration: every
option, the digests of `arms.tsv`, the GAP sources, each staged executable and
the FLINT, NTL, Givaro, OpenBLAS, GMP and gf2x libraries it loads, plus the GAP
version text and the stage's `build-options.txt`. A `call` event records the phase, order, arm, round, outcome,
time and coefficient digest. gf2's coefficients are kept in full. A `unit`
event carries the medians, the denominator and the ratio. A rerun into the
same directory skips the calls already logged and refuses a log of another
run identity or mode. `--check` is part of the identity, so a check and a timed
run take separate directories.

## Running

```sh
bash experiments/binpoly-compare/run.sh stage
bash experiments/binpoly-compare/run.sh check charpoly 1024 --qualify 1,63,64,65
bash experiments/binpoly-compare/run.sh indicate minpoly 1024
```

`stage` builds the native arms into `$GF2_EXT_ROOT/8398f25e/stage`. It writes
`SHA256SUMS`, `versions.txt` and `build-options.txt`, which records every compile
and configure command. The arms link against the system FLINT, NTL and
FFLAS-FFPACK, and against the native and native-LTO prefixes that
[`stage-references.sh`](../gfpn-compare/ext/stage-references.sh) installs for
@/issue/47c1538f. That script builds no LTO NTL. When it is missing, `stage`
builds one into `$GF2_EXT_ROOT/8398f25e/ntl-native-lto`. The source is the same
NTL 11.6.0, configured like the native build, compiled with
`-O3 -march=native -flto` and linked with `-flto`.

`window` and `indicate` build the driver and run the timed unit. `window` pins
it to `GF2_CCX1_CPUS`, by default one thread per core of one L3 group. Its
result is a stated one and needs a quiet host, which the caller arranges.
`indicate` pins it to `GF2_INDICATION_CPUS` and labels it an indication. Output
goes to
`${BINPOLY_COMPARE_OUT:-$GF2_EXT_ROOT/8398f25e/runs}/<dir>/<op>-<order>/`,
where `<dir>` is `window`, `indication` or `check`.

The stated result takes these eight runs. @/issue/8398f25e records the observed
duration of each.

```sh
bash experiments/binpoly-compare/run.sh window charpoly 1024
bash experiments/binpoly-compare/run.sh window charpoly 2048
bash experiments/binpoly-compare/run.sh window charpoly 4096
bash experiments/binpoly-compare/run.sh window charpoly 8192
bash experiments/binpoly-compare/run.sh window minpoly 1024
bash experiments/binpoly-compare/run.sh window minpoly 2048
bash experiments/binpoly-compare/run.sh window minpoly 4096
bash experiments/binpoly-compare/run.sh window minpoly 8192
```
