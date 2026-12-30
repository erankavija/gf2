# Finite-field arithmetic

`gf2-core` implements each field family with a representation chosen for
when its parameters become known: at compile time through const generics
and zero-sized configuration types, or at run time through a shared field
handle. Every scalar element type implements `gf2_core::field::FiniteField`,
so polynomial, matrix and coding code is written once over that trait.

## Choosing a field type

| Field | Type | Parameters fixed | Applies when |
|---|---|---|---|
| $\mathrm{GF}(2)$, vectors and matrices | `BitVec`, `BitSlice`, `BitMatrix`, `SpBitMatrix` | n/a | Binary linear algebra and codes over $\mathrm{GF}(2)$ |
| $\mathrm{GF}(2)$, scalar | `gfp::Fp<2>` | compile time | A generic algorithm needs $\mathrm{GF}(2)$ as a `FiniteField` |
| $\mathrm{GF}(2^m)$, single word | `gf2m::Gf2mField_<V>`, `Gf2mElement_<V>` | run time | $m$ or the polynomial is a runtime value, with $m <$ `V::BITS` |
| $\mathrm{GF}(2^m)$, multi-word | `gf2m::Gf2mWide<N, Cfg>` | compile time | $m$ and the polynomial are constants, including $m > 127$ |
| $\mathrm{GF}(p)$ | `gfp::Fp<P>` | compile time | Prime $P$ with $1 < P \le 2^{63}$ |
| $\mathrm{GF}(p)$, Goldilocks | `gfp::specialized::GoldilocksFp` | compile time | $P = 2^{64} - 2^{32} + 1$, outside the `Fp<P>` bound |
| $\mathrm{GF}(p^m)$, towers | `gfpn::QuadraticExt<C>`, `gfpn::CubicExt<C>` | compile time | Degree 2 and 3 steps defined by a binomial $x^r - \beta$, nested to build $\mathrm{GF}(p^4)$, $\mathrm{GF}(p^6)$ and so on |
| $\mathrm{GF}(q^d)$, any degree | `gfpn::QuotientField`, `gfpn::QuotientElement` | run time | Base field and modulus are runtime values; the base may itself be an extension |
| $\mathrm{GF}(q^d)$, any degree | `gfpn::ConstQuotient<R, C>` | compile time | The same quotient with base, degree and modulus fixed by a type |

`gf2-algebra` adds packed elements, vectors and matrices over
$\mathbb{F}_3$, $\mathbb{F}_5$ and $\mathbb{F}_7$ for its permanent
algorithms, each implementing `PackedField<Fp<P>>`. `Bipedal3` holds 64
$\mathbb{F}_3$ lanes in two `u64` bit-planes, `Packed5` holds 64
$\mathbb{F}_5$ lanes in three bit-planes, and `Packed7` holds 16
$\mathbb{F}_7$ lanes in 4-bit slots of one `u64`, combined through lookup
tables.

## $\mathrm{GF}(2)$

Bit vectors and matrices pack $\mathrm{GF}(2)$ elements into `u64` words
under `@/inv/canonical-bit-indexing`: bit $i$ lives in word `i >> 6` at mask
`1u64 << (i & 63)`, and padding bits above the length are zero.

`Fp<2>` stores one bit and uses `^` and `&`. It is the base field of
`field::extension::BinaryPrimeExt`, which witnesses
$\mathrm{GF}(2) \subset \mathrm{GF}(2^m)$ for a runtime binary field.

## $\mathrm{GF}(2^m)$

Elements and defining polynomials are stored as integers whose bit $i$ is
the coefficient of $x^i$. The single-word type keeps its leading term
explicit at bit $m$, so $x^4 + x + 1$ is `0b10011`. The multi-word
configuration stores only the low $M$ bits and leaves the leading
coefficient implicit.

### Single-word runtime fields

`Gf2mField_<V>` is generic over the sealed `UintExt` storage trait (`u8`
through `u128`); `Gf2mField` is the `u64` alias. A field holds its
parameters behind an `Arc`, and every element carries a clone of that
handle. Arithmetic accepts operands with the same degree and defining
polynomial. Sharing a handle avoids the parameter comparison.
`with_resources(ResourcePolicy::Prepare)` builds logarithms and powers for
multiplication and inversion through degree 16. The default `Ordinary`
leaves these tables absent even after multiplication. Mixed arithmetic
uses the more restrictive handle, including in-place updates and zero
results. `Prohibit` wins over `Ordinary`, then `Prepare`. Between equal
policies a scalar result keeps the left operand's handle; an entry of a
matrix or vector result carries the handle of one operand, unspecified
which. Conversions take the destination handle.

`Gf2mField::gf256()` uses $x^8 + x^4 + x^3 + x^2 + 1$ (0x11D) and
`Gf2mField::gf65536()` the DVB-T2 polynomial
$x^{16} + x^5 + x^3 + x^2 + 1$; both are the degree's entry of
`PrimitivePolynomialDatabase::standard`.

### Multi-word compile-time fields

`Gf2mWide<N, Cfg>` stores $N$ little-endian `u64` words and is `Copy`. The
zero-sized `Gf2mWideConfig<N>` implementor fixes $M$ and the modulus as
associated constants, with $64(N - 1) < M \le 64N$, so elements carry no
runtime parameters. The implementor guarantees irreducibility; the type
does not check it.

### Optional precomputation

The [`ResourcePolicy` rustdoc](../../crates/gf2-core/src/field/resources.rs)
describes the governed tables, first-use costs and retention bounds.
`FiniteField::resource_policy` reports the choice on an element.
`Ordinary` builds tables when a selected route first needs them. `Prepare`
requests optional precomputation. Selecting either marker costs no setup.
Calling `prepare_resources()` on an element constructs the admitted tables
determined by that element and binds them on the calling thread. `Prohibit`
prevents both construction and reads, even after another worker prepares
the same field.

For example, at degrees 2 through 8 use `Prepared<Gf2mWide<1, Cfg>>` or
`Prohibited<Gf2mWide<1, Cfg>>` to carry the choice through generic operations;
for a prime below 2^16 use `Prepared<Fp<P>>` or `Prohibited<Fp<P>>`.
The unmarked type uses `Ordinary`. The marker leaves the polynomial basis and
field identity unchanged. `Rebound::rebound` changes the marker explicitly,
and `convert_element` uses the destination's policy.

Compile-time constants such as Barrett reducers are outside the policy's
scope. So are workspace buffers, with one exception: under `Prohibit`,
matrix products over an extension field free the coefficient planes and
packing buffers of their panel route before the operation returns. The
retention limits and release of all other idle buffers are described at
`gf2_core::field::panel_gemm::release_thread_scratch`. Newton–John
rows are operand-dependent scratch. The wide carrier declines the
Newton–John route under `Prohibit` along with its other byte hooks.

### Byte-wide GF(2^m), degree 2 to 8

`Gf2mByte<Cfg>` stores one element of $\mathrm{GF}(2^m)$ per byte, for the
degree $2 \le M \le 8$ and modulus of a `Gf2mWideConfig<1>`; its
constructors reject other degrees at compile time. `FieldVec` and
`FieldMatrix` over it hold one byte per element, where a `Gf2mWide<1, Cfg>`
element of the same field takes 8 bytes and a `Gf2mElement` 16, so the
generic API over those carriers moves 8 and 16 times the memory per element.
For $M \le 8$ the byte carrier is the storage choice for vectors and
matrices.

`Gf256<Cfg>` is `Gf2mByte<Cfg>` at degree 8. `gf2m::Poly11d` (0x11D, the
field of `Gf2mField::gf256()`) and `gf2m::Poly11b` (0x11B, AES) are
provided, so `FieldMatrix<Gf256<Poly11d>>` names a matrix over that field.

`Prepared<Gf256<Poly11d>>` and `Prohibited<Gf256<Poly11d>>` select the
[resource policy](#optional-precomputation) without changing the layout.
Conversion to and from `Gf2mWide<1, Cfg, R>` preserves the marker `R`.
Ordinary and Prepare share split products and inverses with that carrier.
The policy also governs the quartic elimination tables and triangular
decode workspace. Prohibit uses one-word arithmetic for scalar products
and inverses. Operand-derived Newton–John and M4RM rows are scratch.
The tower and CRT maps, binary expansion tables and Karatsuba spread
table are compile-time constants.

At degree 8, scalar products and axpy use split tables by default. Dense
products normally run the blocked byte kernel. Squares of order divisible by 64
can use
[bit-sliced Karatsuba](../../crates/gf2-core/src/gf2m/gf256_karatsuba.rs).
Three levels reduce the product of eight binary coefficient planes to
27 independent `BitMatrix` products. Reduction uses the configured field
modulus. With parallelism enabled, the current pool shares the products.
Each binary product runs serially.

The default requires an order above the byte kernel's cache block width.
Parallel execution also requires at least one product per worker and one
block depth of inner indices per worker to amortize serial splitting and
joining. A binary row ending in a partial vector requires two block depths
because a table load can cross a vector boundary.
Parallel base-product batches keep the byte kernel.

Products over one-word binary fields of degree 9 through 64 use the same
plane construction on rectangular shapes: one binary plane per coefficient,
Karatsuba over the planes and one fold by the defining polynomial. The
default admits a product whose shortest dimension spans a 64-element
transpose tile, one backend vector of words per coefficient and the side of
a word square filling L1d. For comparisons, `Routes::with_sliced_product`
selects a bit-sliced route per call.

An elimination update on the shapes the whole-product route selects packs
both operands into scratch, forms the blocked byte product and adds it back.
Below degree 8, a dense product tries the
[packed Newton–John routes](acceleration-architecture.md#route-selection)
before the blocked byte product. An elimination update uses packed
Newton–John tables on the shapes the whole-product route selects. See
[`gf256.rs`](../../crates/gf2-core/src/gf2m/gf256.rs),
[`elimination.rs`](../../crates/gf2-core/src/gf2m/elimination.rs) and
[`newton_john.rs`](../../crates/gf2-core/src/gf2m/newton_john.rs).

The byte views of
[`gf256_bytes.rs`](../../crates/gf2-core/src/gf2m/gf256_bytes.rs), the one
module of `gf2-core` that contains `unsafe`, let a caller's byte buffer serve
as element storage without a copy, including as the row-major storage
`FieldMatrix::from_row_major` takes. `Gf2mByte::from_byte_slice`,
`from_byte_slice_mut` and `from_byte_vec` check that every byte is below
$2^M$, and their `_unchecked` forms leave that to the caller.
`Gf2mByte::as_byte_slice` and `into_byte_vec` return the bytes. The writable
view `as_byte_slice_mut` exists at degree 8 only, where every byte is an
element; `as_byte_slice_mut_unchecked` serves every degree and leaves each
written byte below $2^M$ to the caller.
[`experiments/gf256-baselines`](../../experiments/gf256-baselines/README.md)
times the generic API over `Gf256<Cfg>` beside the byte-region API.

### Multiplication strategy

Runtime `Gf2mElement_` products in `u64` and `u128` storage use the first
applicable route in this order:

1. Prepared log and antilog tables when the resolved handle uses `Prepare`
   and $m \le 16$, so the table can store residues in 16 bits.
2. With `simd` and `u64` storage, the detected fused carry-less product and
   Barrett kernel, or the split carry-less product and Barrett reduction if
   only the raw product kernel is available. The monic modulus must fit in
   one word, so $m < 64$.
3. With `simd` and `u64` storage, the detected combined multiplication and
   reduction kernel.
4. With `u128` storage and $m > 64$, a two-word carry-less product with
   Barrett reduction.
5. Portable shift-and-reduce multiplication. It uses a `u64` residue at
   degrees up to 64 even when storage is `u128`.

The one-word SIMD bundle requires x86-64 with PCLMULQDQ and SSE4.1.
[`gf2m::field`](../../crates/gf2-core/src/gf2m/field.rs),
[`gf2m` kernel detection](../../crates/gf2-kernels-simd/src/gf2m.rs)

Batch and region entry points dispatch separately:

- `gf2m::batch::{batch_mul, batch_square}` run a vector kernel for
  $m \in \{8, 16, 32\}$ under the `simd` feature on hosts reporting AVX2,
  VPCLMULQDQ, PCLMULQDQ and SSE4.1, and per-element scalar multiplication
  otherwise; both produce identical results.
- $\mathrm{GF}(2^8)$ byte regions and byte matrices, through
  `Gf2mField::gf256_scale`, `Gf2mField::gf256_axpy` and
  `Gf2mField::gf256_gemm`, run the kernels of `gf2_kernels_simd::gf256_region`.
  The kernels multiply by a constant using two 16-entry nibble tables built
  once per reduction polynomial under `Ordinary` and `Prepare`. The split
  tables are optional precomputation. Matrix packing buffers are scratch.
  The kernels apply the tables through `vpshufb` under
  the `simd` feature on AVX2 hosts and by scalar lookup otherwise.
  `kernels::ops::xor_bytes_inplace` uses the same
  dispatch for field addition on arbitrarily aligned byte slices.
  By default, classical GEMM over a single-word representation
  (`u64`-backed `Gf2mElement` or `Gf2mWide<1, Cfg>`) copies its operands
  into bytes and runs the same blocked product. AXPY makes one table-lookup
  pass. Under `Prohibit` both carriers decline the table-based AXPY hook.
  Standalone runtime byte operations, including resolved AXPY and both
  GEMM layouts, use shift-and-reduce arithmetic without tables.
- `Gf2mWide` products all pass through one carry-less dispatch whose
  predicate is stated in the rustdoc of
  [`crates/gf2-core/src/gf2m/wide.rs`](../../crates/gf2-core/src/gf2m/wide.rs). Widths without
  their own kernel, and slices of any length through `clmul_slice`, split by
  Karatsuba down to the widest kernel the host has, or to single-word
  products on the portable lane. Each split halves the operand or cuts it at
  a multiple of the widest power-of-two kernel width, whichever needs fewer
  basecase word products; `ClmulSplit` overrides the basecase and that width.

The suites
[`gf256_table_conformance.rs`](../../crates/gf2-core/tests/gf256_table_conformance.rs),
[`gf256_bytes_conformance.rs`](../../crates/gf2-core/tests/gf256_bytes_conformance.rs)
and
[`clmul_wide_conformance.rs`](../../crates/gf2-core/tests/clmul_wide_conformance.rs)
hold each dispatched path to the portable result;
[`clmul_split_conformance.rs`](../../crates/gf2-core/tests/clmul_split_conformance.rs)
holds the split to it at every operand length around each split point, and the
unit suite of `gf2_kernels_simd::gf256_region` holds every byte-region backend
to the definition.

## $\mathrm{GF}(p)$

`Fp<P>` exposes canonical values in $[0, P)$ while choosing its storage
form at compile time from `gfp::specialized::classify(P)`:

- Canonical storage for Mersenne primes $2^n - 1$ with $n \ge 31$ and Proth
  primes $k \cdot 2^n + 1$ with $n \ge 24$, reduced by shape-specific
  reducers.
- Montgomery form $aR \bmod P$, $R = 2^{64}$, for every other odd prime;
  `new` and `value` convert in and out.
- Bitwise storage for $P = 2$.

Primality of $P$ is the caller's obligation. Element-wise vector operations
on `field::FieldVec` consult `gfp::SimdVecOps`, which routes eligible primes
to AVX2 kernels under the `simd` feature and returns to the scalar loop
otherwise. Primes that implement `field::TwoAdicField` additionally support
the radix-2 NTT behind `FieldPoly::mul_ntt`.

## $\mathrm{GF}(p^m)$

`QuadraticExt<C>` represents $c_0 + c_1 u$ with $u^2 = \beta$, and
`CubicExt<C>` represents $c_0 + c_1 v + c_2 v^2$ with $v^3 = \beta$, where
the `ExtConfig` implementor `C` names the base field and the non-residue
$\beta$. Towers nest these types. The Karatsuba products use three
base-field multiplications in [`QuadraticExt`](../../crates/gf2-core/src/gfpn/quadratic.rs)
and six in [`CubicExt`](../../crates/gf2-core/src/gfpn/cubic.rs), plus one
and two multiplications by $\beta$, respectively.
`field::extension::ConstExt` records a `Declared` certificate basis for
$\beta$. A caller that proves $x^r - \beta$ irreducible with
`field::prove_irreducible` can supply the stronger certificate.

`QuotientField` represents $B[x]/(f)$ for any base $B$ implementing
`FieldIdentity` and any monic $f$. Elements store $\deg f$ coefficients in
ascending order. `QuotientField::new` decides irreducibility of $f$;
`from_certificate` reuses a held certificate; and
`from_certificate_unchecked` trusts it. `ConstQuotient<R, C>` presents the
same field with the modulus as an associated constant, and both forms share
one `FieldId`, so `convert_element` between them is the identity on
canonical coordinates. Runtime element multiplication convolves coefficients
and folds the high powers by the monic modulus. Runtime multiply-add and
`ConstQuotient` multiplication interleave the fold with Horner steps.
[`gfpn::quotient`](../../crates/gf2-core/src/gfpn/quotient.rs)

For the batched case, `gfpn::BatchExtField` stores many extension elements
in a structure-of-arrays layout, so each extension product reduces to
base-field vector operations.

### Matrix products

`FieldMatrix` products over `QuadraticExt`, `CubicExt`, `QuotientElement`
(from `QuotientField`) and `ConstQuotient` share the coefficient-panel route.
For a non-empty $m \times k$ by $k \times n$ product, let $d$ be the degree
over the immediate base field $B$, $L$ the width of its GEMM kernel at that
shape, and $E$ the private L1 data cache capacity in elements of $B$, with a
minimum of one. Once $mkn$ reaches $\lceil LE/d^2\rceil$, the owning
product gathers each operand into one base-field matrix per coefficient.
The kernel width is the vector lane count, the number of
output cells in a scalar register block, or one for per-cell scalar work.
View products and fused updates require the extension carrier to advertise
coefficient panels. Under the default policy, $B$ must also offer a kernel
width greater than one, a classical whole-product kernel, or its own panel route.
[`field::panel_gemm`](../../crates/gf2-core/src/field/panel_gemm.rs)

The panels use evaluation and interpolation when $d \ge 3$, the prime
subfield supplies the $2d-2$ finite evaluation points ($p \ge 2d-2$),
and $L$ is at most four. The leading coefficient supplies the point at
infinity.

Evaluation is compact when $B$ is a prime field whose product at that
shape is a byte-lane row-panel kernel, $p \ge 2d-2$, and
$(2d-1)(p-1)^2 \le 2^{16}-1$. Each operand's panels are encoded once as
byte residues. Each point is evaluated in 16-bit lanes and reduced once,
and the base kernel multiplies the pair. The products accumulate in
16-bit sums, weighted by interpolation composed with reduction modulo the
carrier's polynomial, and each output coefficient is reduced once.
Compact evaluation is also selected when the $K(d)$ Karatsuba products
exceed the $2d-1$ evaluation products and the saved kernel vectors cover
the transform vectors:
$(K(d)-(2d-1))\,mn\lceil k/L\rceil \ge \lceil (w_e(mk+kn) + w_r\,mn)/\lceil L/2\rceil\rceil$.
Here $w_e$ counts the nonzero weights of the points other than zero and
infinity plus one reduction for each, and $w_r$ the nonzero weights of
the composed interpolation and reduction, which depend on the modulus.
Other shapes and fields admitted to the panel route use Karatsuba. Both
algorithms reconstruct the result modulo the carrier's monic polynomial. Every base-field product dispatches again, so towers
recurse one level at a time. The owning Karatsuba product can fold moduli
with coefficients in $\{0, 1, -1\}$ using sums and differences and write
the reconstructed elements directly.
[`field::panel_gemm`](../../crates/gf2-core/src/field/panel_gemm.rs)

For a prime base, the characteristic, product shape and available kernels
determine the route. For balanced digits let $b$ be the bit length of
$p-1$ and $s$ the largest positive width with $k 2^{2s} \le 2^{53}$.

| Prime field | GEMM route |
|---|---|
| $p=2$ | Bitwise field arithmetic |
| $3 \le p \le 251$ | Byte lanes, with an integer panel for skinny outputs at 251 |
| $251 < p < 2^{16}$ | u16 panel or f64 cascade for wide outputs, with $k_c(p-1)^2 \le 2^{53}$ per cascade chunk |
| $p=2^{31}-1$ | Mersenne31 row-major strips or transposed dots |
| Other canonical Mersenne and Proth primes, and `GoldilocksFp` | Canonical field arithmetic |
| Other Montgomery primes above $2^{16}$ | Exact binary64 products on AVX2/FMA, or a portable integer block |

Full-length digit products use $D=\lceil b/s\rceil$ digits. One product per digit
and one per unordered pair give $D(D+1)/2$ products, hence one, three, six
and ten products for the first four bands. Each digit has magnitude at
most $2^{s-1}$, so a pair sum fits the exact signed-dot bound. Where the
operand magnitude and tile footprint admit it, automatic dispatch multiplies
centred words directly in exact inner chunks. It sums the partial dots in
signed integers and performs one Montgomery reduction per output. By default
a full register tile must fit the output and the smaller operand must fill
at least private L2 at eight bytes per packed coefficient. Equality requires
that concurrent work fit in one wave. `MontgomeryGemm` exposes the route,
footprint cutoff, tile, panel group and digit width.
[`reference::prime_gemm_route`](../../crates/gf2-core/src/reference.rs)
reports the route for `Fp<P, M>` under the marker's dispatch.

With `parallel` and a base kernel that supports concurrent panel
products, independent products can use the calling Rayon pool. Compact
evaluation uses it when the larger operand panel reaches the evaluation
operand threshold, private L2 by default: it encodes panels and evaluates the
right operand per point as separate tasks, then gives each worker a block of
output rows across every point.
Recursive Karatsuba batches also require at least one vector chunk of work
per base element that fits in private L2,
counting $m n \lceil k/L\rceil$ chunks per base product. Small-prime
byte-lane batches schedule one task per product unless the last wave
leaves workers idle and there are more L2-sized chunks of work than
products. In that case the products pack concurrently, then row tasks
share their packed operands.
[`reference::BytePrimeBatch`](../../crates/gf2-core/src/reference.rs)
can force either schedule for comparisons.
[`gfp::block_gemm`](../../crates/gf2-core/src/gfp/block_gemm.rs),
[`field::panel_gemm`](../../crates/gf2-core/src/field/panel_gemm.rs)

Below the owning product's threshold, per-cell dot products use the
carrier's arithmetic. `ConstQuotient` accumulates unreduced polynomial
coefficients, then reduces the coefficients and folds by the modulus once
per chunk. The chunk holds the base field's unreduced product budget
divided by $d$, rounded down. If that budget cannot hold one extension
product, each product is fully reduced.
[`gfpn::quotient`](../../crates/gf2-core/src/gfpn/quotient.rs)

### Elimination, polynomials and sparse products

Blocked dense elimination uses a packed log-table dot product for eligible
small extensions. It prefers a fused panel update when the shape admits
panels and the number of base products is within the configured limit.
Without an admitted table, the fused update selects panels or per-cell
arithmetic. The coordinate encoding limits the eligible field orders.
The [resource policy](../../crates/gf2-core/src/field/resources.rs) admits
eligible tables that fit private L2 under `Ordinary`, all eligible tables
under `Prepare` and none under `Prohibit`.
[`field::matrix`](../../crates/gf2-core/src/field/matrix.rs),
[`field::packed_powers`](../../crates/gf2-core/src/field/packed_powers.rs)

Krylov products for matrix polynomials reuse a stack of base-field
coefficient panels across matrix-vector calls. Cyclic decomposition uses
packed-power tables for basis reduction and chain-polynomial arithmetic
when admitted, and base-field coefficients otherwise. One-word binary
fields keep the residual of basis reduction unreduced across all basis
columns.
[`field::charpoly`](../../crates/gf2-core/src/field/charpoly.rs),
[`field::panel_gemm`](../../crates/gf2-core/src/field/panel_gemm.rs)

Sparse matrix-vector and sparse-times-dense products try admitted log tables
with packed prime-coordinate sums, then bounded two-half convolution, then
the carrier kernels. A sparse-times-dense column block for the log route fits
the smaller of the private L1 data cache and the space left beside the table
in L2, with a minimum of one column for a nonempty right-hand side. When
`Prepare` admits a table larger than L2, the block uses L1d alone.
Matrices retain their logs or the packed halves of forward convolution,
except under `Prohibit`.
[`field::sparse_matrix`](../../crates/gf2-core/src/field/sparse_matrix.rs)

Convolution requires encodable prime-base quotient coordinates and a policy
that admits retaining the packing. For prime $p$ and degree $d$ between
four and the word width, each half holds at most $h=\lceil d/2\rceil$
coefficients in digits of $b=\lfloor 64/h\rfloor$ bits. A nonempty row of
weight $w$ fits when $4wh(p-1)^2 \le 2^b-1$. The route requires at least one
such row and uses carrier arithmetic for heavier rows.
[`field::sparse_matrix::convolution`](../../crates/gf2-core/src/field/sparse_matrix/convolution.rs)

The `ConstQuotient` CSR matrix-vector kernel delays reduction when the base
field can accumulate at least $d$ unreduced products, enough for one
extension product at relative degree $d$. Its CSR matrix-matrix kernel
requires the same budget, $d=2$ and at least two output columns. It reuses
each sparse entry's folded shift by $x$ across those columns.
For AXPY, `ConstQuotient` applies a $d \times d$ base-field multiplication
map when the base's whole-product kernel accepts the batch shape.
[`gfpn::quotient`](../../crates/gf2-core/src/gfpn/quotient.rs)

With automatic selection, sparse-times-sparse
products over odd prime-base quotients within the convolution digit and fold
bounds first try packed powers. This route
applies when the packed power table is admitted, the pair count covers
encoding of unprepared inputs and a full period, and each left row fits the power lanes. The
accumulator adds packed powers with the polynomial already reduced.
When packed powers are unavailable, bounded convolution packs centred
coefficients into signed words. For degree $n$ and prime $p$, the convolution
bound $n\lfloor p/2\rfloor^2$ must fit the positive half of a digit of
$\lfloor 64/n\rfloor$ bits. Each column accumulates the convolution before
folding the high powers by the defining polynomial. The absolute bounds
through this fold, multiplied by the row overlap, must fit signed 32-bit
slots.
Both packed routes reduce the coefficient sums once per touched column.
The output traversal scans a bitmap when the row visits at least one pair
per bitmap word and sorts a list of touched columns for lighter rows.
Outside the digit or fold bounds, an odd prime-base quotient uses carrier
arithmetic directly.
[`field::sparse_matrix::packed_matmul`](../../crates/gf2-core/src/field/sparse_matrix/packed_matmul.rs)

When neither packed route applies, the product can look up decoded generator
powers for drop-free elements when the policy admits the enlarged table.
Automatic selection requires enough pairs to cover the logs of the inputs
and the $q-1$ decoded powers for field order $q$. `prepare_resources` on a
matrix, or a field under `Prepare`, removes the logs of that input from the
count. Logs retained by earlier products leave the selection unchanged. The
carrier's arithmetic is the fallback when the table route is unavailable.
Automatic sparse RREF offers its batch scaling hook at every absolute degree
except two, where it uses direct field products.
[`field::sparse_matrix`](../../crates/gf2-core/src/field/sparse_matrix.rs)

[Tune extension-field matrix routes](../how-to/select-acceleration.md#tune-extension-field-matrix-routes)
describes the caller overrides.

## Defining polynomials

Arithmetic in $\mathrm{GF}(2^m)$ is correct for any irreducible defining
polynomial. Primitivity, where $x$ itself generates the multiplicative
group, matters when an application identifies $\alpha$ with $x$, as BCH and
Reed–Solomon root sets do. `with_resources(ResourcePolicy::Prepare)` searches for a generator starting
at $x$ and builds its tables from the first one found;
`primitive_element()` returns it. Standards-defined codes use the
polynomial their standard fixes; `gf2_coding::bch::dvb_t2::DvbBchParams`
carries the DVB-T2 BCH field polynomials of `@/citation/Etsi2015`.

### Validation

`Gf2mField_::new` takes irreducibility on trust. Each check below is opt-in:

- `field::extension::BinaryPrimeExt::new` decides irreducibility with
  `field::prove_irreducible` and fails with a factor witness for a reducible
  polynomial.
- `Gf2mField::verify_primitive` tests irreducibility (Rabin's criterion)
  and then checks $x^{(2^m - 1)/q} \ne 1$ for each prime factor $q$ of
  $2^m - 1$.
- `primitive_polys::is_primitive_u128` decides primitivity directly from the
  polynomial's bits for degrees through 127, using complete order
  factorizations checked by deterministic primality tests.

### Polynomial database

`primitive_polys::PrimitivePolynomialDatabase` returns polynomials in the
single-word encoding. Its guarantee depends on the accessor and degree, and
the module rustdoc of
[`primitive_polys.rs`](../../crates/gf2-core/src/primitive_polys.rs) states
the covered degrees, each entry's source and the test that verifies it:

- `standard(m)` entries are primitive; its degree-32 entry is the Conway
  polynomial.
- `standard_u128(m)` extends the catalogue into `u128` degrees. Every entry
  is primitive, checked by `standard_u128_entries_primitivity`; its Rustdoc
  states the rule that selects an entry where the cited source lists a
  non-primitive one.
- `verify(m, poly)` returns `Matches`, `Conflict` or `Unknown` against
  `standard(m)`, and `trinomials(m)` lists the catalogued trinomials.

`gf2m::generation::PrimitiveGenerator` searches for primitive polynomials by
exhaustive, trinomial or pentanomial strategy.

### Deterministic modulus selection

`field::select_modulus(base, degree)` returns a monic irreducible modulus
over any base field, so selecting over an extension yields a relative
presentation. It takes the registry's Conway entry, then its other verified
entry, and otherwise enumerates candidates in a fixed rank order (constant
coefficient fastest) and returns the first that `prove_irreducible` accepts.
The order is part of the `FieldId` contract: equal base and degree always
select the same presentation. `field::modulus_select::SelectExtension`
builds a validated `QuotientField` or `BinaryPrimeExt` from the selection.

## Shared contracts

`FiniteField::Wide` is an unreduced accumulator type, and
`FiniteField::max_unreduced_additions` bounds how many products it absorbs
before `reduce_wide`. `Fp<P>` accumulates in `u128`; binary fields
accumulate in `Self`, because XOR never overflows. Extension towers inherit
their base field's bound. Dot products and matrix kernels defer reduction up
to that bound. Binary fields of one word replace the `Self` accumulator in
dot products, dense matrix-vector products, and sparse matrix-vector and
sparse-times-dense products that no packed route takes: they XOR unreduced
carry-less products and Barrett-reduce once per output, with PCLMULQDQ where
the host has it. Two-word sparse matrix-vector and sparse-times-dense
products accumulate in the same way. The native routes of sparse transposed
and sparse-times-sparse products reduce each product.
[`gf2m::wide`](../../crates/gf2-core/src/gf2m/wide.rs)

Each field family runs the shared law suite in
`gf2_core::field::axiom_tests` (feature `test-support`) under
`@/inv/finite-field-laws`, and every accelerated path matches its portable
result under `@/inv/backend-behavioral-equivalence`.
