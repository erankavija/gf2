//! Coordinate sources, matrix families and field declarations shared by the
//! extension-carrier conformance suites.

// Each suite uses a subset of the shared items.
#![allow(dead_code)]

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, ExtConfig, QuadraticExt, QuotientElement, QuotientField,
};

pub(crate) const ORDERS: [usize; 5] = [0, 1, 63, 64, 65];

include!("gf2m_word_configs.rs");

/// $p_{62} = 2^{62} - 57$, whose `Fp` packed hook declines.
pub(crate) const P62: u64 = 4_611_686_018_427_387_847;

pub(crate) struct WideTower;
impl ExtConfig for WideTower {
    type BaseField = Fp<P62>;
    const NON_RESIDUE: Fp<P62> = Fp::new(P62 - 1);
}
pub(crate) struct WideCubic;
impl ExtConfig for WideCubic {
    type BaseField = Fp<P62>;
    const NON_RESIDUE: Fp<P62> = Fp::new(2);
}

/// SplitMix64 step: the deterministic coordinate source of the suites.
pub(crate) fn mix(mut state: u64) -> u64 {
    gf2_core::rng::splitmix64(&mut state)
}

/// A prime-field coordinate: `p - 1` for every seed divisible by 5, uniform
/// otherwise.
pub(crate) fn coordinate<const P: u64>(seed: u64) -> Fp<P> {
    if seed.is_multiple_of(5) {
        Fp::new(P - 1)
    } else {
        Fp::new(mix(seed) % P)
    }
}

pub(crate) fn prime_products<const P: u64>() -> impl Iterator<Item = [FieldMatrix<Fp<P>>; 2]> {
    ORDERS.into_iter().flat_map(|k| {
        [(0, 63), (1, 64), (3, 65), (63, 0), (64, 1), (65, 3), (k, k)]
            .into_iter()
            .map(move |(m, n)| {
                let minus_one = Fp::<P>::new(P - 1);
                let a = FieldMatrix::new(m, k, minus_one);
                let mut b = FieldMatrix::new(k, n, minus_one);
                for i in 0..k {
                    for j in 1..n {
                        b.set(i, j, coordinate((i * n + j) as u64));
                    }
                }
                [a, b]
            })
    })
}

pub(crate) struct Gf4;
impl ConstQuotientConfig<2> for Gf4 {
    type BaseField = Fp<2>;
    const MODULUS: [Fp<2>; 2] = [Fp::new(1), Fp::new(1)];
}

pub(crate) fn binary_product() -> [FieldMatrix<ConstQuotient<2, Gf4>>; 2] {
    let zero = ConstQuotient::<2, Gf4>::zero();
    let element = const_quotient::<2, Gf4>(coordinate::<2>);
    [7, 41].map(|salt| random(64, salt, &zero, &element))
}

pub(crate) fn random<F: FiniteField>(
    n: usize,
    salt: u64,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(n, n, zero.clone());
    for r in 0..n {
        for c in 0..n {
            out.set(r, c, element(mix(salt ^ ((r * n + c) as u64) << 8) >> 1));
        }
    }
    out
}

pub(crate) fn nonzero<F: FiniteField>(salt: u64, element: &impl Fn(u64) -> F) -> F {
    (0..)
        .map(|i| element(mix(salt + i) >> 1))
        .find(|e| !e.is_zero())
        .expect("the coordinate source yields a nonzero element")
}

pub(crate) fn diagonal<F: FiniteField>(
    n: usize,
    zero: &F,
    entry: impl Fn(usize) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(n, n, zero.clone());
    for i in 0..n {
        out.set(i, i, entry(i));
    }
    out
}

/// The scalar matrix of one nonzero coordinate-source element.
pub(crate) fn scalar<F: FiniteField>(
    n: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let c = nonzero(17, element);
    diagonal(n, zero, |_| c.clone())
}

/// The companion matrix of a random monic polynomial of degree `n`.
pub(crate) fn companion<F: FiniteField>(
    n: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(n, n, zero.clone());
    let one = zero.one_like();
    for i in 1..n {
        out.set(i, i - 1, one.clone());
    }
    for i in 0..n {
        out.set(i, n - 1, -element(mix(31 + i as u64) >> 1));
    }
    out
}

/// Places `blocks` down the diagonal of an `n × n` matrix.
pub(crate) fn direct_sum<F: FiniteField>(
    n: usize,
    zero: &F,
    blocks: &[FieldMatrix<F>],
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(n, n, zero.clone());
    let mut o = 0;
    for block in blocks {
        for r in 0..block.rows() {
            for c in 0..block.cols() {
                out.set(o + r, o + c, block.get(r, c).clone());
            }
        }
        o += block.rows();
    }
    assert_eq!(o, n);
    out
}

/// Copies of one random block of order `size` down the diagonal, with a
/// random remainder block filling the order.
pub(crate) fn repeated_blocks<F: FiniteField>(
    n: usize,
    size: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let block = random(size, 53, zero, element);
    let copies = n / size;
    let mut blocks = vec![block; copies];
    blocks.push(random(n - copies * size, 59, zero, element));
    direct_sum(n, zero, &blocks)
}

pub(crate) struct Fp7Beta3;
impl ExtConfig for Fp7Beta3 {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::new(3);
}
pub(crate) type Gf49Tower = QuadraticExt<Fp7Beta3>;

/// $x^5 + 2x + 1$ over $\mathbb{F}_3$, the comparison grid's presentation.
pub(crate) struct Gf243;
impl ConstQuotientConfig<5> for Gf243 {
    type BaseField = Fp<3>;
    const MODULUS: [Fp<3>; 5] = [Fp::new(1), Fp::new(2), Fp::new(0), Fp::new(0), Fp::new(0)];
}

/// $x^2 + 6x + 3$ over $\mathbb{F}_7$, the comparison grid's presentation.
pub(crate) struct Gf49A;
impl ConstQuotientConfig<2> for Gf49A {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

/// $x^3 + 6x^2 + 4$ over $\mathbb{F}_7$, the comparison grid's presentation.
pub(crate) struct Gf343;
impl ConstQuotientConfig<3> for Gf343 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 3] = [Fp::new(4), Fp::new(0), Fp::new(6)];
}

/// $x^2 + 29x + 3$ over $\mathbb{F}_{31}$, the comparison grid's presentation.
pub(crate) struct Gf961;
impl ConstQuotientConfig<2> for Gf961 {
    type BaseField = Fp<31>;
    const MODULUS: [Fp<31>; 2] = [Fp::new(3), Fp::new(29)];
}

pub(crate) fn const_quotient<const R: usize, C: ConstQuotientConfig<R>>(
    coordinate: impl Fn(u64) -> C::BaseField,
) -> impl Fn(u64) -> ConstQuotient<R, C> {
    move |seed| ConstQuotient::new(std::array::from_fn(|i| coordinate(seed + i as u64)))
}

pub(crate) fn runtime_field<const P: u64>(modulus: Vec<Fp<P>>) -> QuotientField<Fp<P>> {
    QuotientField::new(Fp::<P>::zero(), FieldPoly::new(modulus)).unwrap()
}

pub(crate) fn runtime_element<const P: u64>(
    field: &QuotientField<Fp<P>>,
    degree: usize,
) -> impl Fn(u64) -> QuotientElement<Fp<P>> + '_ {
    move |seed| {
        field
            .element((0..degree).map(|i| coordinate(seed + i as u64)).collect())
            .unwrap()
    }
}

#[cfg(all(feature = "parallel", feature = "tuning-profile"))]
pub(crate) fn degree_five_product(
    m: usize,
    k: usize,
    n: usize,
) -> [FieldMatrix<ConstQuotient<5, Gf243>>; 2] {
    type F = ConstQuotient<5, Gf243>;
    let matrix = |r, c, salt| {
        let mut out = FieldMatrix::<F>::new(r, c, F::zero());
        for i in 0..r {
            for j in 0..c {
                out.set(
                    i,
                    j,
                    F::new(std::array::from_fn(|t| {
                        Fp::new(
                            ((i * i + 3 * j * j + i * j + t * t + t * (i + j) + salt) % 3) as u64,
                        )
                    })),
                );
            }
        }
        out
    };
    [matrix(m, k, 1), matrix(k, n, 2)]
}
