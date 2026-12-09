# Finite-field linear algebra at scale

This tutorial runs dense linear algebra over $\mathrm{GF}(2^{31}-1)$ and its
quadratic extension with `gf2-core`'s `FieldMatrix`: multiplication, PLE
decomposition, solving, inversion and the characteristic polynomial. Each
result is checked against an identity; the sections below state what each
check establishes. The code is the example program
[`field_linear_algebra.rs`](../../crates/gf2-core/examples/field_linear_algebra.rs);
[`field_linear_algebra_example.rs`](../../crates/gf2-core/tests/field_linear_algebra_example.rs)
runs it at small dimensions in the fast test tier.

## Run it

```text
cargo run --release -p gf2-core --example field_linear_algebra -- \
    --n 1024 --charpoly-n 512 --seed 2
```

`--n` sizes the product, PLE, solve and inverse operands (default 512),
`--charpoly-n` the characteristic-polynomial operand (default 256), and
`--seed` the `StdRng` stream (default 1). The program prints one line per
field and exits non-zero naming the first identity that fails:

```text
GF(2^31 - 1): n = 1024, rank 1024, charpoly degree 512: all identities hold in <elapsed>
GF((2^31 - 1)^2): n = 1024, rank 1024, charpoly degree 512: all identities hold in <elapsed>
```

Each line ends with the host's wall-clock time for that field, an
unbenchmarked observation; performance claims follow
`@/inv/benchmark-backed-performance`.

## Choose the field representation

`FieldMatrix<F>` and its algorithms are generic over `FiniteField`; the
constructors `zeros`, `identity` and `random` additionally require
`ConstField`, a `Copy` carrier whose field is fixed by its type. The
representation is therefore a type choice:

- `Fp<P>` is $\mathrm{GF}(P)$ for a const prime $P \le 2^{63}$. Mersenne
  primes $2^n - 1$ ($n \ge 31$) and Proth primes $k \cdot 2^n + 1$
  ($n \ge 24$) are stored canonically with specialised reduction; other odd
  primes are stored in Montgomery form. `GoldilocksFp` covers $2^{64} - 2^{32} + 1$.
- `QuadraticExt<C>` and `CubicExt<C>` build $\mathrm{GF}(p^2)$ and
  $\mathrm{GF}(p^3)$ from an `ExtConfig` that names the base field and a
  non-residue $\beta$; they nest into towers.
- `ConstQuotient` fixes an arbitrary-degree polynomial quotient in the type;
  `QuotientElement` and `Gf2mElement` carry a runtime modulus and run the
  same generic algorithms without the `ConstField` constructors.

The example declares a Mersenne prime field and its quadratic extension by
$u^2 = -1$, which is irreducible because $p \equiv 3 \pmod 4$:

```rust
type Mersenne31 = Fp<2_147_483_647>;

/// GF(p^2) = GF(p)[u]/(u^2 + 1); -1 is a non-residue because p = 3 mod 4.
struct MinusOne;
impl ExtConfig for MinusOne {
    type BaseField = Mersenne31;
    const NON_RESIDUE: Mersenne31 = Mersenne31::new(2_147_483_646);
}
type Mersenne31Sq = QuadraticExt<MinusOne>;
```

One generic function `check_field<F: ConstField>` then serves both fields;
only the element sampler differs:

```rust
check_field::<Mersenne31>("GF(2^31 - 1)", params, || rng.gen())?;
check_field::<Mersenne31Sq>("GF((2^31 - 1)^2)", params, || {
    Mersenne31Sq::new(rng.gen(), rng.gen())
})?;
```

## Build large matrices

Rows are `FieldVec<F>` values and `FieldMatrix::from_rows` assembles them
into row-major storage:

```rust
let mut vector = |len: usize| (0..len).map(|_| sample()).collect::<FieldVec<F>>();
let mut matrix = |n: usize| FieldMatrix::from_rows((0..n).map(|_| vector(n)).collect());
```

## Multiply

Unless a field hook replaces it, `gemm` is cache-blocked and accumulates each
dot product in the field's `Wide` type, reducing once per
`F::max_unreduced_additions()` terms;
extension towers inherit the bound of their prime base. The product check
is probabilistic: one Freivalds probe $x$ compares $(AB)x$ with $A(Bx)$ in
$O(n^2)$ operations. A wrong product passes with probability at most $1/|F|$
for a uniform probe; the sampler reduces uniform 64-bit words modulo $p$,
which raises the bound to at most $(1+\varepsilon)/|F|$ with
$\varepsilon < 2^{-30}$.

```rust
let ab = gemm(&a, &b);
ensure(&ab * &x == &a * &(&b * &x), "(A B) x = A (B x)")?;
```

## Decompose, solve and invert

`ple` consumes the matrix and returns a reusable factorization. The example
factors a copy so it can check its answers against $A$. The same factorization
serves `inv` and `solve`, which return `None` exactly when the square input is
rank-deficient. `into_factors` then extracts the row permutation $P$, unit
lower-trapezoidal $L$ and row-echelon $E$, with $PLE = A$ for any shape and rank.
The checks of $PLE = A$, $AA^{-1} = I$ and $Ay = b$ use exact equality.

```rust
let factors = a.clone().ple();
let rank = factors.rank();
let rhs = &a * &x;
match factors.inv() {
    Some(a_inv) => {
        ensure(rank == n, "invertible A has full rank")?;
        ensure(gemm(&a, &a_inv) == FieldMatrix::identity(n), "A A^-1 = I")?;
        let y = factors.solve(&rhs).ok_or(format!("{name}: solve failed"))?;
        ensure(&a * &y == rhs, "A y - b = 0")?;
    }
    None => ensure(rank < n, "singular A is rank-deficient")?,
}

let (p, l, e) = factors.into_factors();
ensure(p.apply(&gemm(&l, &e)) == a, "P L E = A")?;
```

For rank-deficient systems, compose `row_echelon` and `nullspace` from the
same PLE module.

## Reduce a packed binary matrix

For a packed binary parity-check matrix `h`, the reduced matrix and rank
give a basis of independent checks and the code dimension. Dense
`FieldMatrix` has the same two RREF methods.

```rust
let (reduced, rank) = h.rref();
let dimension = h.cols() - rank;
// The first `rank` rows of `reduced` are independent checks.
```

To select parity coordinates, request the pivot columns. The row permutation
also identifies the original checks that supplied the pivots.

```rust
let form = h.rref_with_metadata();
let parity_columns = &form.pivot_cols;
let independent_checks = &form.row_perm.indices()[..form.rank];
```

Both methods search from the left. On `BitMatrix`,
`h.rref_with_order(PivotOrder::RightToLeft)` selects the rightmost independent
columns as parity coordinates. For square packed matrices, `a.solve(&b)`
returns the unique solution and `a.inv()` returns the inverse. Both return
`None` when the matrix is singular.

## Characteristic polynomial

`charpoly` returns $\chi_C(x) = \det(xI - C)$ as a `FieldPoly<F>`. The
program checks three coefficients exactly against independently computed
values: $\chi_C$ is monic of degree $k$, its $x^{k-1}$ coefficient is
$-\operatorname{tr}(C)$, and its constant term is $(-1)^k \det(C)$. These
are necessary conditions; the remaining $k - 2$ coefficients are unchecked.

```rust
let k = cp.rows();
let chi = cp.charpoly();
let sign = if k % 2 == 0 { F::one() } else { -F::one() };
ensure(
    chi.degree() == Some(k) && chi.coeff(k).is_one(),
    "charpoly is monic of degree k",
)?;
ensure(
    k == 0 || chi.coeff(k - 1) == -cp.trace(),
    "charpoly trace coefficient",
)?;
ensure(
    chi.coeff(0) == sign * cp.det(),
    "charpoly determinant coefficient",
)?;
```

## Adapt it

Replace `Mersenne31` with another `Fp<P>` or `ExtConfig` declaration and
supply a matching sampler; `check_field` is unchanged. API contracts, panics
and complexity for each operation are in the `gf2_core::field::matrix`
rustdoc
(`cargo doc -p gf2-core --no-deps`).
