# Performance evidence

This page names, for each comparison gf2 makes against another implementation,
the reference and the build configuration that makes it the reference's
fastest, the gf2 path measured, the harness and the command that reproduces it.
Measured ratios, intervals and result tables are recorded in the issue each
entry cites, under `@/inv/committed-evidence-budget`.
A comparison uses the reference's fastest configuration at matched output
(`@/inv/performance-deliverable`).

A result is a run on a quiet host, which the caller arranges. Each harness
takes the result mode from its command line, `--window` or the `window`
subcommand, and labels any other run an indication. Each entry's **Output**
line states what its harness prints and where it writes.
Each harness's README states its timing method and statistic.
[Timed gf2 executables](#timed-gf2-executables) states which of them carry
`test-support`.
The LDPC, encoder, cutover and permanent wrappers select up to four cores
of one shared L3 group for indications. `GF2_INDICATION_CPUS`
overrides that list within the current affinity. `CUTOVER_CORES` takes
precedence for the cutover harness.
Each command produces a result and runs from the root of a worktree at the
revision under test. Comparator trees and input bundles are staged outside the
repository and named by the environment variables shown; `GF2_EXT_ROOT` is the
staging directory of the host. [Reproduce a performance
measurement](../how-to/reproduce-performance-evidence.md) walks through one
harness end to end.

## Reference builds

The table identifies the builds each comparison uses, including installed
packages and clients compiled by the harness. The options make each the
reference's fastest build on the host; a host with another instruction set
rebuilds with the same options. Where a harness compares several
configurations of one reference, it selects the fastest checked one per cell.

| Reference | Build options | Backend selection |
|---|---|---|
| AFF3CT v4.7.0 | [AFF3CT build options and link dependencies](../how-to/reproduce-performance-evidence.md#build-aff3ct) | Compile-time SIMD from `-march=native`; the harness requests scalar or inter-frame SIMD and the precision per run |
| srsRAN Project 25.10 | [`build.rs`](../../experiments/encode-compare/external/build.rs) compiles `SRSRAN_SOURCES` and the adapter with `cc`, `-std=c++17 -O3 -march=native`, and `NDEBUG` | [`srsran_nr.cpp`](../../experiments/encode-compare/external/cpp/srsran_nr.cpp) constructs `ldpc_encoder_avx2` when `__builtin_cpu_supports("avx2")` is true and `ldpc_encoder_generic` otherwise, plus `ldpc_rate_matcher_impl`. srsRAN 25.10 has no AVX-512 LDPC encoder, so AVX2 is its fastest x86 encoder |
| bchlib | Compiled by the comparison binary's build with `-O3 -march=native`, once with run-time parameters and once with `CONFIG_BCH_CONST_PARAMS` fixed to each cell's $(m, t)$ | The faster build per cell |
| gf2x 1.3.0 | [Carry-less product staging script](../../experiments/clmul-compare/stage-references.sh) | PCLMULQDQ low-level multiplication, detected by configure; the fastest prefix per size |
| ISA-L | [GF(2^8) staging script](../../experiments/gf256-baselines/stage-references.sh) | The multibinary entry point `gf_vect_mad` selects among its SSE, AVX, AVX2 and AVX-512 variants, GFNI ones included, by CPUID at load |
| M4RI | [GF(2^8) staging script](../../experiments/gf256-baselines/stage-references.sh) | The library's SSE2 kernels |
| M4RIE | The [GF(2^8) staging script](../../experiments/gf256-baselines/stage-references.sh) builds the byte-field reference. The $\mathrm{GF}(p^n)$ C11 client uses `pkg-config --cflags --libs m4rie` against the system library | The byte-field comparison names its three multiplication routines. The $\mathrm{GF}(p^n)$ client uses sliced Karatsuba and bilinear GEMM |
| FLINT 3.6.0 | The $\mathrm{GF}(p^n)$ stages are `system`, `native` and `native-lto`. Native FLINT uses `--enable-shared --disable-static --enable-pthread --enable-assembly --enable-avx2`, `-O3 -march=native`, OpenBLAS and required `fft_small` detection. `native-lto` adds `--enable-lto` and `-funroll-loops` and builds only the dense client | Eligible `fq_nmod`, `fq_zech` and `fq` configurations with automatic selection or forced KS or classical GEMM. The system stage also builds the `fq_nmod` dense conversion client for sparse RREF |
| NTL 11.6.0, reference image | Both builds use `SHARED=on NTL_GMP_LIP=on` and NTL's default compiler flags. The `/opt/ntl-gf2x` build also uses `NTL_GF2X_LIB=on GF2X_PREFIX=/usr/local` | `ntl_bitpoly_bench` runs against every configuration `benchmarks/run.sh` is given, by default both image builds, and the fastest is the denominator per cell. It tests irreducibility with `IterIrredTest`, NTL's only `GF2X` irreducibility test. The other image clients use `/usr/local` because gf2x speeds up `GF2X` and slows GF(2^32) matrix multiplication |
| NTL 11.6.0, $\mathrm{GF}(p^n)$ | Installed system library or `native` with `SHARED=on NATIVE=on NTL_GMP_LIP=on NTL_GF2X_LIB=on NTL_THREADS=on NTL_THREAD_BOOST=on`, `CXXFLAGS=-O3`, and system GMP and gf2x | Eligible `zz_pE`, `ZZ_pE` and `GF2E` configurations |
| LinBox 1.7.1 and fflas-ffpack 2.5.0 with Givaro 4.2.2 | System libraries and OpenBLAS. The Givaro dense and LinBox Toom–Cook clients use `pkg-config` flags and build in sequential and `-fopenmp` variants. Both sparse clients use `-fopenmp -DDISABLE_COMMENTATOR`. The system `-parallel` builds add `-DGFPN_PARALLEL_ENTRY`. The `native` stage also builds the LinBox sparse client against native NTL | Dense `MatrixDomain`, Classic `fgemm` and Toom–Cook, plus CSR sparse products. The system LinBox sparse builds and the native LinBox sparse client include `GF2E` arms |

ISA-L, M4RI and M4RIE install into one prefix, `$GF2_EXT_ROOT/6c6b09b1/prefix`.

The pinned reference image uses its own [gf2x build recipe](../../benchmarks/Containerfile).
The image build checks for the gf2x shared library and compiles probes against
both NTL configuration headers to verify where `NTL_GF2X_LIB` is enabled.

For $\mathrm{GF}(p^n)$, the denominator is the lowest eligible timed reference
median within the workload and worker budget. The core-set budget considers
one worker and the size of the CPU set. The
[client build script](../../experiments/gfpn-compare/ext/build.sh) compiles the
C11 and C++17 clients with `-O3 -march=native`. The
[reference staging script](../../experiments/gfpn-compare/ext/stage-references.sh)
builds the libraries and clients for all three stages by default.

<a id="timed-gf2-executables"></a>

## Timed gf2 executables

The `test-support` feature of a gf2 crate adds observation stores and route
overrides for tests. A bench or example inside a library crate carries it
through the crate's dev-dependency on itself. The table states which gf2
crates of each timed executable carry it, as Cargo resolves them.
`experiments/common/timed_features.test.py` compares this column with Cargo.

The last column states which thread makes the timed gf2 call: the main thread,
threads of the harness's own outside every Rayon pool, or a pool worker. "No
pool" and "no pool entry" mean that the timed call hands no work to a pool,
because it opens no Rayon work or runs with one worker. A parallel call from
the main thread includes the hand-over to the pool and the wait for it.

| Comparison | Timed gf2 executable | Crates with `test-support` | Calling thread |
|---|---|---|---|
| [LDPC decoding](#ldpc-decode-aff3ct) | `-p aff3ct-ldpc-gaps --bin gf2-fast-bench` | `gf2-sim` | own threads, no pool |
| [BCH encoding](#integrated-bch-encode) | `--manifest-path experiments/encode-compare/external/Cargo.toml --bin encode-compare` | none | own threads, no pool |
| [BCH encoding, cutover](#integrated-bch-encode) | `-p gf2-coding --example bch_cutover` in a tree edited by `drop_test_support` | none | main, no pool entry |
| [NR LDPC encoding](#nr-ldpc-encode) | `--manifest-path experiments/encode-compare/external/Cargo.toml --bin encode-compare` | none | own threads, no pool |
| [Binary polynomial multiplication](#gf2x-long-product) | `--manifest-path experiments/clmul-compare/external/Cargo.toml --bin clmul-compare` | none | main, no pool entry |
| [GF($2^8$) region and matrix products](#gf256-region) | `-p gf256-baselines --bin gf256-baselines` | none | main, no pool entry |
| [$\mathrm{GF}(p^n)$ matrix operations](#gfpn-matrix-operations) | `-p gfpn-compare --bin gfpn-gf2-arm` | none | one core: worker of a pool of one; core set: main; `-pool-worker` arms: pool worker |
| [$\mathrm{GF}(p^n)$ scaling curves](../../experiments/gfpn-compare/README.md) | `-p gfpn-compare --example scaling-cell` | none | main; arm `gf2-pool-worker`: pool worker |
| [Batched $\mathbb{F}_3$ permanent](#f3-permanent-batched-avx2) | `-p permanent-benchmarks --features simd,test-support --bench batched_f3_permanent` | `gf2-algebra` | main, no pool entry |
| [Binary polynomial gcd and irreducibility](../../benchmarks/README.md#running) | `-p bitpoly-ntl --bin bitpoly-ntl` | none | main, no pool entry |
| [Square GF(2) products](../../benchmarks/README.md#square-bitmatrix-product-on-k-workers) | `-p gf2-core --features parallel --bench fieldmatrix_gemm` | `gf2-core`, `gf2-kernels-simd` | main |
| [Rectangular products](../../benchmarks/README.md#staging-and-verification) | `-p gf2-core --bench fieldmatrix_gemm` | `gf2-core`, `gf2-kernels-simd` | main, no pool entry |
| [Dense operations of the reference window](../../benchmarks/README.md#staging-and-verification) | `-p gf2-core --bench fieldmatrix_dense` in a tree edited by `drop_test_support` | none | main, no pool entry |
| [Sparse RREF](../../benchmarks/sparse-rref.py) | `-p gf2-coding --features bench-csv --example sparse_smoke_emit_expected` | `gf2-coding`, `gf2-core`, `gf2-kernels-simd` | main, no pool entry |
| [GF(2) characteristic and minimal polynomials](../../experiments/binpoly-compare/README.md) | `-p binpoly-compare --bin binpoly-compare` | none | main, no pool entry |
| [Polynomial factorization](polynomial-factorization.md) | `-p poly-factor-compare --bin poly-factor-compare` | none | main, no pool entry |

## Comparisons

<a id="ldpc-decode-aff3ct"></a>

### LDPC decoding against AFF3CT

- **Issues:** @/issue/07ca8585 (check-node update and decode cells),
  @/issue/1358d6ab (integrated tree), @/issue/de311215 (QC route).
- **Reference:** AFF3CT v4.7.0 (`@/citation/Cassagne2019`) belief-propagation
  decoders, built as in [Reference builds](#reference-builds). The fastest
  configuration is the best, at each worker, batch and pinning cell, over the
  harness's inventory of schedules, scalar and inter-frame SIMD modes,
  precisions, quantizer scales, update rules and iteration caps. The harness
  names every configuration it leaves out with the reason. Scalar flooding f32
  normalized min-sum is the matched algorithm and the other configurations bound
  it from above.
- **gf2 path:** on the DVB-T2 rate-$1/2$ normal frame (`@/citation/Etsi2015`) and
  the NR base graph 1 mother code at lifting $Z = 384$
  (`@/citation/ThreeGpp2017`), over recorded f32 LLR bundles with syndrome
  stopping. `default` is `LdpcBatchDecoder::new` on the standard's constructor.
  `auto-route`, `single`, `lanes` and `qc` are flooding normalized min-sum with
  factor $0.75$ and iteration cap $50$; `layered` and `raw-layered` are the i8
  `LayeredDecoder` under the corpus code's `LayeredConfig` with cap $25$, the
  latter on the parity-check edges alone. Every arm records the route each
  worker executed and whether it is the library's default for the code, batch
  and worker count. The
  [harness documentation](../../experiments/aff3ct-ldpc-gaps/README.md) says
  which arms select a route or settings explicitly.
- **Harness:** [`experiments/aff3ct-ldpc-gaps`](../../experiments/aff3ct-ldpc-gaps/README.md),
  with `aff3ct-fast-bench` and `gf2-fast-bench` as the two arms, both built with
  `-C target-cpu=native`. For $P$ available physical cores and $T$ logical CPUs,
  pinned (workers, batch) cells are $(1,1)$, $(1,8)$, $(1,16)$, $(1,32)$,
  $(P,8)$, $(P,16)$, $(P,32)$ and $(T,16)$. $(P,16)$ and $(T,16)$ also run
  unpinned. The harness merges duplicate cells and excludes, by name, AFF3CT
  configurations whose native wave does not divide the batch.
- **Output:** the host line, the SHA-256 of both executables and of AFF3CT's
  static library, then per code a table of frames per second, information
  throughput, frame errors, iteration cap and executed gf2 route per decoder, and
  the ratio to the best AFF3CT frames per second of the best gf2 arm, of the
  public default, and over flooding decoders only,
  at `target/aff3ct-ldpc-gaps/quick-compare/<UTC>.txt`.
- **Command:**

  ```sh
  GF2_AFF3CT_ROOT="$GF2_EXT_ROOT/c077a88b/aff3ct" \
  GF2_LDPC_BUNDLES="$BUNDLES" \
      bash experiments/aff3ct-ldpc-gaps/quick-compare.sh --window
  ```

  `BUNDLES` holds one bundle per code of at least $\max(32P, 16T)$ frames, so
  that every worker decodes frames of its own. The harness documentation says
  how to write one.


<a id="integrated-bch-encode"></a>

### BCH encoding against AFF3CT and bchlib

- **Issues:** @/issue/1358d6ab (DVB-T2 and mother-code comparison),
  @/issue/040bc2b8 (DVB-T2 outer codes), @/issue/fd9d5416 (cutover).
- **Reference:** bchlib (`@/citation/Bchlib2026`) `bch_encode` in both builds of
  [Reference builds](#reference-builds); in the cutover comparison also AFF3CT
  `Encoder_BCH` and `Encoder_BCH_inter` at int8 and int32 and, for
  generator-matrix materialization, M4RI `mzd_echelonize_m4ri` and
  `mzd_echelonize_pluq`. Each cutover gf2 row gives a ratio and verdict
  against each external arm's fastest valid configuration in that cell.
- **gf2 path, `compare.sh bch`:** `DvbT2BchCode::encode_into` over the
  rate-$1/2$ outer codes $(7200, 7032)$ and $(32400, 32208)$
  (`@/citation/Etsi2015`), cycling a pool of $1$ or $256$ distinct messages.
- **gf2 path, `../../experiments/encode-compare/cutover.sh`:**
  The W1 counted cell (D-7) is the like-for-like comparison.
  `BatchEncoder::encode_batch_into` on `LayoutView`/`DvbT2BchCode` reuses the
  workspace and codeword buffers. The allocating `BatchEncoder::encode_batch`
  row is an unlike comparison under @/inv/performance-deliverable. Its timed
  call allocates the new batch and drops the previous one. Neither bchlib nor
  AFF3CT allocates or frees memory in its timed call. Batches contain $1$,
  $16$, $256$ or $4096$ messages. Preparation, view cloning and profile
  installation occur outside timing. W2 times `generator_matrix`, against
  external arms over the rows of `experiments/encode-compare/src/cutover/harness.rs`.
- **`../../experiments/encode-compare/compare.sh bch`:** validates every arm's
  output against gf2 before timing and runs an untimed warmup.
- **`../../experiments/encode-compare/cutover.sh`:** digests each configuration's
  first timed call.
- Messages are seeded, inputs are converted to each arm's native format before
  timing, and builds use `-C target-cpu=native`.
- **Harness:** [`experiments/encode-compare`](../../experiments/encode-compare/README.md).
- **Output:** `../../experiments/encode-compare/compare.sh` prints the SHA-256 of the binary and of AFF3CT's static
  library and writes `target/encode-compare/<suite>-<UTC>.md`. `cutover.sh` prints the host and the SHA-256 of each
  measured binary and of the AFF3CT and M4RI libraries, writes the table and the
  raw rounds to `target/encode-compare/cutover/<UTC>/`, and labels a run without
  `--window` an indication measured on `CUTOVER_CORES`. A row gives the median and
  range over rounds; a configuration whose projected call exceeds
  `CUTOVER_CALL_BUDGET_S` is reported as a projection and not run.
- **Command:**

  ```sh
  GF2_SRSRAN_ROOT="$GF2_EXT_ROOT/c077a88b/srsran" \
  GF2_AFF3CT_ROOT="$GF2_EXT_ROOT/c077a88b/aff3ct" \
  GF2_BCHLIB_ROOT="$GF2_EXT_ROOT/040bc2b8/bchlib" \
      bash experiments/encode-compare/compare.sh bch --window
  ```

  The cutover comparison runs `../../experiments/encode-compare/cutover.sh` with `GF2_M4RI_ROOT` naming the M4RI
  prefix and `CUTOVER_ROUNDS=3` and `CUTOVER_CALL_BUDGET_S=2000` set:

  ```sh
  CUTOVER_CALL_BUDGET_S=2000 CUTOVER_ROUNDS=3 \
  GF2_SRSRAN_ROOT="$GF2_EXT_ROOT/c077a88b/srsran" \
  GF2_AFF3CT_ROOT="$GF2_EXT_ROOT/c077a88b/aff3ct" \
  GF2_BCHLIB_ROOT="$GF2_EXT_ROOT/040bc2b8/bchlib" \
  GF2_M4RI_ROOT="$GF2_EXT_ROOT/6c6b09b1/prefix" \
      bash experiments/encode-compare/cutover.sh --window
  ```

<a id="nr-ldpc-encode"></a>

### NR rate-matched LDPC encoding against srsRAN and AFF3CT

- **Issues:** @/issue/12fdeb5b (baselines), @/issue/be6d6f45 (word-wise encoder).
- **Reference:** srsRAN Project 25.10 (`@/citation/Srsran2026`), whose adapter
  constructs `ldpc_encoder_avx2` when `__builtin_cpu_supports("avx2")` is true
  and `ldpc_encoder_generic` otherwise, with `ldpc_rate_matcher_impl`, and
  AFF3CT v4.7.0
  `Encoder_LDPC_QC_fast` with `Puncturer_5G` at int8 and int32 bits, both built
  as in [Reference builds](#reference-builds).
- **gf2 path:** rate-matched encoding per `@/citation/ThreeGpp2017` from $k$
  information bits to $n$ transmitted bits in `BitVec` form, redundancy version
  $0$, one bit per symbol, built `-C target-cpu=native`, at the worker counts
  `ENCODE_COMPARE_WORKERS` lists. The default uses one worker and one per
  available physical core. Counts above the available logical CPU count
  are skipped. Every configuration
  passes a bit-exact equivalence gate, and a cell where AFF3CT derives another
  base graph or lifting size is reported and skipped; whole consumer, warm.
- **Harness:** [`experiments/encode-compare`](../../experiments/encode-compare/README.md).
- **Output:** the SHA-256 of the binary and of AFF3CT's static library, then the
  table at `target/encode-compare/nr-<UTC>.md`.
- **Command:**

  ```sh
  GF2_SRSRAN_ROOT="$GF2_EXT_ROOT/c077a88b/srsran" \
  GF2_AFF3CT_ROOT="$GF2_EXT_ROOT/c077a88b/aff3ct" \
  GF2_BCHLIB_ROOT="$GF2_EXT_ROOT/040bc2b8/bchlib" \
      bash experiments/encode-compare/compare.sh nr --window
  ```

<a id="gf2x-long-product"></a>

### Binary polynomial multiplication against gf2x

- **Issues:** @/issue/53c5a8c0 (crossovers and wide products),
  @/issue/befccab3 (long products).
- **Reference:** gf2x 1.3.0 `gf2x_mul_r` (`@/citation/GfTwoX2026`) with a
  reentrant pool, built as in [Reference builds](#reference-builds) for every
  `prefix-*` install under `GF2_GF2X_ROOT`; the table reports the fastest
  prefix per size.
- **gf2 path:** the unreduced carry-less long product `clmul_slice_overwrite`
  with the `simd` feature at $16$, $64$, $256$, $1000$, $1536$ and $2048$ words
  (`SIZES` in `experiments/clmul-compare/src/lib.rs`). Operands are seeded; the arms agree word for word
  before timing. One core, warm; a rate is the median of the samples
  `experiments/clmul-compare/src/lib.rs` states.
- **Harness:** [`experiments/clmul-compare`](../../experiments/clmul-compare/README.md);
  the harness times no reduced field product.
- **Output:** the host and the SHA-256 of each measured binary and of the gf2x
  library it loads, then a table of products per second, gf2's median over the
  per-prefix builds, gf2x's fastest prefix and their ratio, at
  `target/clmul-compare/<UTC>.md`.
- **Command:**

  ```sh
  GF2_GF2X_ROOT="$GF2_EXT_ROOT/c7113c5a" \
      bash experiments/clmul-compare/compare.sh --window
  ```

<a id="gf256-region"></a>

### GF($2^8$) region and matrix products against ISA-L and M4RIE

- **Issue:** @/issue/c9cb0dd2.
- **Reference:** ISA-L `gf_vect_mad`, and M4RIE's fastest of `mzed_mul`,
  `mzed_mul_newton_john` and bitsliced `mzd_slice_mul_karatsuba`, at modulus
  `0x11D`, built as in [Reference builds](#reference-builds); a row reports the
  fastest reference configuration. The reference arm `experiments/gf256-baselines/ext/arm.c` compiles with
  `cc -O2` and links `-lisal -lm4rie -lm4ri`.
- **gf2 path:** `Gf2mField::gf256_axpy` and `Gf2mField::gf256_gemm`, and the
  generic `FieldVec::axpy` and `FieldMatrix` product over `Gf256`, on one pinned
  core: region multiply-add at 4 KiB, 64 KiB, 1 MiB and 16 MiB and square
  products at $n = 64$, $256$ and $1024$. Both arms draw inputs from one seeded
  stream and agree by checksum before a cell counts.
- **Harness:** [`experiments/gf256-baselines`](../../experiments/gf256-baselines/README.md).
- **Output:** the host line labelled `window` or `indication`, the SHA-256 of
  both measured executables and of the ISA-L and M4RIE libraries, and a row per
  cell in `target/gf256-baselines/table.txt`.
- **Command:**

  ```sh
  GF256_BASELINE_PREFIX="$GF2_EXT_ROOT/6c6b09b1/prefix" \
      bash experiments/gf256-baselines/run.sh --window
  ```

<a id="gfpn-matrix-operations"></a>

### $\mathrm{GF}(p^n)$ matrix operations against FLINT, NTL, LinBox, fflas-ffpack and M4RIE

- **Issue:** @/issue/47c1538f records the measured values.
- **Reference:** The [reference builds](#reference-builds) cover FLINT, NTL,
  LinBox and fflas-ffpack with Givaro, and M4RIE. For binary
  extensions, NTL `GF2E` covers GEMM, RREF, inversion and solving, and LinBox
  with `GF2E` covers sparse products. The driver checks reference outputs
  against gf2 before timing. PLE checks rank and reconstruction with valid
  factors. Sparse RREF uses the labelled FLINT fallback when eligible.
  [`arms.json`](../../experiments/gfpn-compare/arms.json) lists the candidates.
- **gf2 path:** `gfpn-gf2-arm` calls the dense and sparse matrix APIs with
  default settings on pre-imported operands. The frozen grid uses certified
  `ConstQuotient` presentations. Off-grid fields use `Fp<P>` at degree one,
  `ConstQuotient` for odd-characteristic extensions and `Gf2mWide` for binary
  extensions, with a quadratic-over-cubic tower where configured. The run-time
  arm shares `Fp<P>` and uses `QuotientElement` or `Gf2mField_` for supported
  odd-characteristic or binary extensions, respectively. gf2-core is built with
  `parallel`. The driver checks that both gf2-core and gf2-kernels-simd are built
  without `test-support`.
- **Harness:** [`experiments/gfpn-compare/`](../../experiments/gfpn-compare/README.md)
  defines the workload grid, worker budgets and reference selection. Stage
  the reference clients under `GF2_EXT_ROOT` before running the window.
- **Output:** Each snapshot appends to `<snapshot>/execution.jsonl` under
  `GF2_GFPN_COMPARE_OUT`. `indicate` runs one cell with
  the binaries of `run.sh build`. The host line goes to stderr and
  `execution.jsonl.report` beside the journal.
- **Command:** Set `GF2_EXT_ROOT` to the staging root. Optionally export
  `GF2_GFPN_COMPARE_OUT` to choose the output root. This window uses the
  snapshot name `gfpn-repro` and a deadline of 28,800 seconds.

  ```sh
  export GF2_EXT_ROOT="${GF2_EXT_ROOT:?set the reference staging root}"
  bash experiments/gfpn-compare/run.sh window gfpn-repro --deadline-s 28800
  ```

<a id="f3-permanent-batched-avx2"></a>

### Batched $\mathbb{F}_3$ permanent kernel

- **Issue:** @/issue/ddd0c6ee.
- **Reference:** the scalar one-word kernel and the direct single-matrix AVX2
  kernel of the same tree, in the same `cargo bench` release build.
- **gf2 path:** the four-matrix batched AVX2 kernel on Ryser permanents over
  $\mathbb{F}_3$ in the bipedal encoding (`@/citation/Scheinerman2024`) at
  $n \in \{8, 12, 16, 20, 24, 28\}$, four matrices per call, $32$
  deterministic fixture groups from seed root `0xddd0c6ee00000000`. The three
  backends' outputs are checked equal before each size is timed, and an
  untimed doubling calibration sets each backend's call count.
- **Harness:** the `batched_f3_permanent` bench of
  [`experiments/permanent-benchmarks`](../../experiments/permanent-benchmarks/README.md),
  one execution of five $250$ ms repetitions per backend and size.
- **Output:** one raw CSV row per execution, repetition, size and backend with
  calls, matrices, elapsed nanoseconds and nanoseconds per matrix, beside the
  host name, CPU model, kernel, governor, source revision, a dirty-source flag
  and the compiler version. The harness prints no executable digest and
  computes no ratio, dispersion or interval. The wrapper prints the labelled
  host line to stderr and `<output>.report`. With `--window` it pins to the selected
  shared L3 group.
- **Procedure:** a fresh process per execution, five executions
  (`--execution 1` to `--execution 5`) appended to one CSV, each recording a
  different fixture start. A backend's pooled rate at a size is its matrices
  summed over all rows divided by its elapsed time summed over all rows; a
  speedup is the ratio of two pooled rates. Dispersion across executions is
  computed from the per-execution pooled rates of the CSV.
- **Command:** the command of
  [Reproduce a performance measurement](../how-to/reproduce-performance-evidence.md#run-a-measurement),
  run once for each `--execution` value with `--append` and a common
  `--output`:

  ```sh
  for execution in 1 2 3 4 5; do
      bash experiments/permanent-benchmarks/run.sh --window \
          --execution "$execution" --repetitions 5 --target-ms 250 \
          --append --output target/benchmarks/f3-repro.csv
  done
  ```

## Comparisons without an in-tree harness

The core route (native against tuned-portable build) and LDPC decoder route
(tuned against conservative selectors) have no harness in the tree;
@/issue/31727c57 records their methods and measured values. NR LLR
de-rate-matching against AFF3CT `Puncturer_5G::depuncture` has no harness in the
tree; @/issue/eda07788 records its method and measured values. The core route
and the de-rate-matching call gf2 from the main thread and the decoder route
from threads of its harness, all outside every Rayon pool.
