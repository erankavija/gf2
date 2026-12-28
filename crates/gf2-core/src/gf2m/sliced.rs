//! Polynomial products of binary coefficient planes.

use super::byte_table::GemmShape;
use super::newton_john::PackedResidue;
use crate::kernels::ops;
use crate::reference::{Choices, Ordinary, Routes, SlicedProduct};
use crate::BitMatrix;

/// The order selected for this call.
pub(super) fn explicit_minimum(routes: Routes) -> Option<usize> {
    match routes.sliced_product {
        SlicedProduct::Automatic => None,
        SlicedProduct::Baseline => Some(usize::MAX),
        SlicedProduct::FromOrder(order) => Some(order.get()),
    }
}

pub(super) fn admitted(routes: Routes, degree: usize, shape: &GemmShape) -> bool {
    if !(9..=64).contains(&degree) {
        return false;
    }
    let side = shape.m.min(shape.k).min(shape.n);
    side >= explicit_minimum(routes).unwrap_or_else(|| structural_minimum(degree))
}

pub(super) fn structural_minimum(degree: usize) -> usize {
    // Require a full transpose tile, one backend vector per coefficient
    // and a direct word square large enough to fill L1d.
    let vector = ops::bind_vector_words(Ordinary, usize::MAX);
    let words = crate::tuning::host_caches().l1d.div_ceil(size_of::<u64>());
    let cache_side = words.saturating_sub(1).isqrt() + 1;
    64.max(degree * vector).max(cache_side)
}

pub(super) fn multiply<F: PackedResidue>(
    routes: Routes,
    w: F::Witness<'_>,
    shape: GemmShape,
    a: &[F],
    b: &[F],
    out: &mut [F],
) {
    let degree = F::degree(w);
    let modulus = F::modulus_low(w);
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    if !crate::field::panel_gemm::in_parallel_base_batch() && rayon::current_num_threads() > 1 {
        return crate::field::matrix::exclude_pool_waits(|| {
            product::<true, _>(routes, degree, modulus, shape, a, b, out)
        });
    }
    product::<false, _>(routes, degree, modulus, shape, a, b, out)
}

fn product<const PARALLEL: bool, F: PackedResidue>(
    routes: Routes,
    degree: usize,
    modulus: u64,
    shape: GemmShape,
    a: &[F],
    b: &[F],
    out: &mut [F],
) {
    let GemmShape { m, k, n } = shape;
    let left = || split(a, m, k, degree);
    let right = || split(b, k, n, degree);
    #[cfg(feature = "parallel")]
    let (a, b) = if PARALLEL {
        rayon::join(left, right)
    } else {
        (left(), right())
    };
    #[cfg(not(feature = "parallel"))]
    let (a, b) = (left(), right());
    // The leaves are the parallel tasks, and a base batch takes this path on
    // its own workers, so each leaf stays on its thread.
    let leaf = |a: &_, b: &_| crate::alg::m4rm::multiply_serial(routes, a, b);
    let mut c = karatsuba::<PARALLEL>(routes, &a, &b, &leaf);
    drop((a, b));
    reduce(routes, &mut c, degree, modulus);
    let transpose = BitMatrix::resolved_block_kernel();
    let write = |(r, row): (usize, &mut [F])| {
        for (j, chunk) in row.chunks_mut(64).enumerate() {
            let mut bits = [0; 64];
            for (dst, plane) in bits.iter_mut().zip(&c) {
                *dst = plane.row_words(r)[j];
            }
            let mut values = [0; 64];
            transpose(&bits, &mut values);
            for (dst, value) in chunk.iter_mut().zip(values) {
                dst.store_residue::<false>(value);
            }
        }
    };
    #[cfg(feature = "parallel")]
    if PARALLEL {
        use rayon::prelude::*;
        return out.par_chunks_mut(n).enumerate().for_each(write);
    }
    out.chunks_mut(n).enumerate().for_each(write);
}

fn split<F: PackedResidue>(a: &[F], rows: usize, cols: usize, degree: usize) -> Vec<BitMatrix> {
    let transpose = BitMatrix::resolved_block_kernel();
    let mut planes: Vec<_> = (0..degree).map(|_| BitMatrix::zeros(rows, cols)).collect();
    for (r, row) in a.chunks_exact(cols).enumerate() {
        for (j, chunk) in row.chunks(64).enumerate() {
            // Zero-extend the last tile before transposing so every plane has a clean tail.
            let mut values = [0; 64];
            for (dst, v) in values.iter_mut().zip(chunk) {
                *dst = v.residue();
            }
            let mut bits = [0; 64];
            transpose(&values, &mut bits);
            for (plane, word) in planes.iter_mut().zip(bits) {
                plane.row_words_mut(r)[j] = word;
            }
        }
    }
    planes
}

/// Reduces polynomial coefficient planes in place.
///
/// # Preconditions
///
/// `modulus` omits the leading `x^degree` term, and `c` contains at most
/// `2 * degree - 1` coefficients.
pub(super) fn reduce(choice: impl Choices, c: &mut Vec<BitMatrix>, degree: usize, modulus: u64) {
    // Descend so each folded high coefficient contributes to later folds.
    while c.len() > degree {
        let top = c.pop().unwrap();
        let shift = c.len() - degree;
        let mut terms = modulus;
        while terms != 0 {
            xor_into(
                choice,
                &mut c[shift + terms.trailing_zeros() as usize],
                &top,
            );
            terms &= terms - 1;
        }
    }
}

fn xor_into(choice: impl Choices, dst: &mut BitMatrix, src: &BitMatrix) {
    let rows = dst.rows();
    let src = src.row_words_block(0, rows);
    ops::bind_xor_inplace(choice, src.len())(dst.row_words_block_mut(0, rows), src);
}

/// Multiplies equal-length coefficient-plane sequences with Karatsuba.
///
/// # Preconditions
///
/// `a` and `b` have the same positive length.
pub(super) fn karatsuba<const PARALLEL: bool>(
    choice: impl Choices,
    a: &[BitMatrix],
    b: &[BitMatrix],
    leaf: &(impl Fn(&BitMatrix, &BitMatrix) -> BitMatrix + Sync),
) -> Vec<BitMatrix> {
    if a.len() == 1 {
        return vec![leaf(&a[0], &b[0])];
    }
    // For odd degrees the low half has one extra coefficient. The
    // missing high coefficients are zero in both sums and products.
    let h = a.len().div_ceil(2);
    let sum = |x: &[BitMatrix]| {
        let mut s = x[..h].to_vec();
        for (dst, src) in s.iter_mut().zip(&x[h..]) {
            xor_into(choice, dst, src);
        }
        s
    };
    let lo = || karatsuba::<PARALLEL>(choice, &a[..h], &b[..h], leaf);
    let hi = || karatsuba::<PARALLEL>(choice, &a[h..], &b[h..], leaf);
    let mid = || karatsuba::<PARALLEL>(choice, &sum(a), &sum(b), leaf);
    #[cfg(feature = "parallel")]
    let products = if PARALLEL {
        rayon::join(|| rayon::join(lo, hi), mid)
    } else {
        ((lo(), hi()), mid())
    };
    #[cfg(not(feature = "parallel"))]
    let products = ((lo(), hi()), mid());
    let ((mut low, mut high), mut cross) = products;

    // Recover A0 B1 + A1 B0 before updating either source. Shifted by h,
    // the middle coefficient fills the gap between low and x^(2h) high.
    let rows = a[0].rows();
    let xor = ops::bind_xor_sources(choice, rows * b[0].stride_words());
    for (i, dst) in cross.iter_mut().enumerate() {
        if i >= high.len() {
            xor_into(choice, dst, &low[i]);
            continue;
        }
        xor(
            dst.row_words_block_mut(0, rows),
            &[
                low[i].row_words_block(0, rows),
                high[i].row_words_block(0, rows),
            ],
        );
    }
    for (dst, src) in low[h..].iter_mut().zip(&cross) {
        xor_into(choice, dst, src);
    }
    for (dst, src) in high.iter_mut().zip(&cross[h..]) {
        xor_into(choice, dst, src);
    }
    low.push(cross.swap_remove(h - 1));
    low.extend(high);
    low
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::{gemm, FieldMatrix};
    use crate::field::FiniteField;
    use crate::gf2m::{DvbT2Degree16, Gf2mWide, Gf2mWideConfig};
    use crate::rng::Lcg;
    #[cfg(feature = "parallel")]
    use std::num::NonZeroUsize;

    fn check_boundary(routes: Routes, side: usize) {
        type F = Gf2mWide<1, DvbT2Degree16>;
        let (m, k, n) = (side, side | 1, side + 2);
        let a = vec![F::from_u64(0x8000); m * k];
        let b = vec![F::from_u64(2); k * n];
        let mut out = vec![F::one(); m * n];
        assert!(F::try_simd_gemm_row_major(
            routes, &a, &b, m, k, n, &mut out, None
        ));
        assert_eq!(
            out,
            vec![F::from_words_unchecked(DvbT2Degree16::MODULUS); m * n]
        );
        assert!(!F::try_simd_gemm_row_major(
            routes,
            &a[..(m - 1) * k],
            &b,
            m - 1,
            k,
            n,
            &mut out[..(m - 1) * n],
            None
        ));
        assert!(out.iter().all(|v| v.words() == &DvbT2Degree16::MODULUS));
    }

    #[test]
    fn word_product_accepts_rectangular_row_major_inputs() {
        check_boundary(Routes::AUTOMATIC, structural_minimum(DvbT2Degree16::M));
    }

    #[test]
    fn word_product_honors_minimum_order() {
        let side = std::num::NonZeroUsize::new(3).unwrap();
        check_boundary(
            Routes::AUTOMATIC.with_sliced_product(crate::reference::SlicedProduct::FromOrder(side)),
            side.get(),
        );
    }

    fn check<F: PackedResidue>(
        zero: F,
        degree: usize,
        modulus: u64,
        (m, k, n): (usize, usize, usize),
    ) {
        let mask = u64::MAX >> (64 - degree);
        let mut rng = Lcg::new(0x4005_f675);
        let mut matrix = |rows, cols| {
            FieldMatrix::from_row_major(
                rows,
                cols,
                (0..rows * cols)
                    .map(|_| {
                        let mut x = zero.clone();
                        x.store_residue::<false>(rng.next_u64() & mask);
                        x
                    })
                    .collect(),
            )
        };
        let a = matrix(m, k);
        let b = matrix(k, n);
        let mut expected = FieldMatrix::new(m, n, zero.clone());
        for i in 0..m {
            for j in 0..n {
                let mut sum = zero.clone();
                for t in 0..k {
                    sum += a.get(i, t) * b.get(t, j);
                }
                expected.set(i, j, sum);
            }
        }
        let actual = gemm(&a, &b);
        assert_eq!(actual, expected);
        if m.min(k).min(n) == 0 {
            return;
        }
        // Exercise the same shapes below the structural threshold.
        let mut forced = FieldMatrix::new(m, n, zero);
        product::<false, _>(
            Routes::AUTOMATIC,
            degree,
            modulus,
            GemmShape { m, k, n },
            a.as_data_slice(),
            b.as_data_slice(),
            forced.as_data_mut_slice(),
        );
        assert_eq!(
            forced, expected,
            "degree {degree}, modulus tail {modulus:#x}"
        );
        if !n.is_multiple_of(64) {
            let a_planes = split(a.as_data_slice(), m, k, degree);
            let b_planes = split(b.as_data_slice(), k, n, degree);
            let mut product_planes =
                karatsuba::<false>(Ordinary, &a_planes, &b_planes, &|x, y| x * y);
            reduce(Ordinary, &mut product_planes, degree, modulus);
            for plane in product_planes {
                for i in 0..m {
                    assert_eq!(plane.row_words(i)[n / 64] >> (n % 64), 0);
                }
            }
        }
    }

    /// The operator control shows that a binary leaf of this shape splits into
    /// row strips on the same pool when it may.
    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn leaves_run_serially_in_parallel_products_and_base_batches() {
        use crate::alg::m4rm::tests::count_strips;
        use crate::field::panel_gemm::with_base_batch;
        use crate::gf2m::newton_john::TypeWitness;

        type F = Gf2mWide<1, DvbT2Degree16>;
        let (m, k, n) = (2048, 256, 256);
        let (x, y) = (
            BitMatrix::random_seeded(m, k, 1),
            BitMatrix::random_seeded(k, n, 2),
        );
        assert!(count_strips(2, || drop(&x * &y)) > 1);
        let elements = |len: usize| -> Vec<F> { (0..len as u64).map(F::from_u64).collect() };
        let (a, b) = (elements(m * k), elements(k * n));
        let mut out = vec![F::one(); m * n];
        let mut run = || {
            multiply(
                Routes::AUTOMATIC,
                TypeWitness::new(),
                GemmShape { m, k, n },
                &a,
                &b,
                &mut out,
            )
        };
        assert_eq!(count_strips(2, &mut run), 0);
        assert_eq!(count_strips(2, || with_base_batch(false, 2, run)), 0);
    }

    #[test]
    fn word_boundaries_and_empty_products() {
        for d in [0, 1, 63, 64, 65] {
            for shape in [(d, 64, 65), (65, d, 63), (63, 65, d)] {
                check(
                    Gf2mWide::<1, DvbT2Degree16>::zero(),
                    DvbT2Degree16::M,
                    DvbT2Degree16::MODULUS[0],
                    shape,
                );
            }
        }
    }

    #[test]
    fn full_word_product() {
        struct Full;
        impl Gf2mWideConfig<1> for Full {
            const M: usize = 64;
            const MODULUS: [u64; 1] = [0x1b];
        }
        check(
            Gf2mWide::<1, Full>::zero(),
            Full::M,
            Full::MODULUS[0],
            (3, 63, 65),
        );
    }

    #[cfg(not(verify_lean))]
    #[test]
    fn runtime_degrees_and_reciprocal_moduli() {
        use crate::gf2m::Gf2mField;
        use crate::primitive_polys::is_primitive_u128;

        for degree in 9..64 {
            let top = 1u64 << degree;
            let poly = (top + 1..)
                .step_by(2)
                .find(|&p| is_primitive_u128(p.into()))
                .unwrap();
            for p in [poly, poly.reverse_bits() >> (63 - degree)] {
                let field = Gf2mField::new(degree, p);
                check(field.element(0), degree, p ^ top, (3, 5, 65));
            }
        }
    }

    #[cfg(not(verify_lean))]
    #[test]
    fn runtime_product_declines_mixed_fields() {
        use crate::gf2m::{Gf2mElement, Gf2mField};
        let field = Gf2mField::gf65536();
        let n = structural_minimum(DvbT2Degree16::M);
        check(
            field.element(0),
            DvbT2Degree16::M,
            DvbT2Degree16::MODULUS[0],
            (n + 1, n, n + 3),
        );
        let a = vec![field.element(2); n * n];
        let mut b = a.clone();
        let mut out = a.clone();
        assert!(Gf2mElement::try_simd_gemm_row_major(
            crate::reference::Routes::AUTOMATIC,
            &a,
            &b,
            n,
            n,
            n,
            &mut out,
            None
        ));
        let product = out.clone();
        b[n * n - 1] = Gf2mField::gf256().element(2);
        assert!(!Gf2mElement::try_simd_gemm_row_major(
            crate::reference::Routes::AUTOMATIC,
            &a,
            &b,
            n,
            n,
            n,
            &mut out,
            None
        ));
        assert_eq!(out, product);
    }

    #[cfg(not(verify_lean))]
    #[test]
    fn runtime_product_declines_a_differing_policy_or_scalar_request() {
        use crate::field::resources::ResourcePolicy::{Ordinary, Prepare, Prohibit};
        use crate::gf2m::{Gf2mElement, Gf2mField};
        let n = structural_minimum(DvbT2Degree16::M);
        for policy in [Ordinary, Prepare, Prohibit] {
            let make = |policy| Gf2mField::gf65536().with_resources(policy);
            let field = make(policy);
            let uniform = vec![field.element(2); n * n];
            let run = |[a, b, out]: [&[Gf2mElement]; 3]| {
                let mut out = out.to_vec();
                let ran = Gf2mElement::try_simd_gemm_row_major(
                    crate::reference::Routes::AUTOMATIC,
                    a,
                    b,
                    n,
                    n,
                    n,
                    &mut out,
                    None,
                );
                (ran, out)
            };
            let others = [Ordinary, Prepare, Prohibit]
                .map(|other| (make(other), other == policy))
                .into_iter()
                .chain([(field.clone().with_scalar_dispatch(true), false)]);
            for (other, admitted) in others {
                for operand in 0..3 {
                    for place in [0, n * n - 1] {
                        let mut changed = uniform.clone();
                        changed[place] = other.element(2);
                        let mut operands = [&uniform[..]; 3];
                        operands[operand] = &changed;
                        let (ran, out) = run(operands);
                        assert_eq!(ran, admitted, "{policy:?} {operand} {place}");
                        if !admitted {
                            assert_eq!(out, operands[2]);
                        }
                    }
                }
            }
        }
    }

    #[cfg(all(feature = "parallel", not(verify_lean)))]
    #[test]
    fn caller_pools_agree_on_rectangular_product() {
        use crate::compute::field::run_in_dedicated_parallel_pool;
        type F = Gf2mWide<1, DvbT2Degree16>;
        let n = structural_minimum(DvbT2Degree16::M);
        let mut rng = Lcg::new(0x4005_f675);
        let mut matrix = |r, c| {
            FieldMatrix::from_row_major(
                r,
                c,
                (0..r * c).map(|_| F::from_u64(rng.next_u64())).collect(),
            )
        };
        let a = matrix(n + 1, n);
        let b = matrix(n, n + 3);
        let run =
            |threads| run_in_dedicated_parallel_pool(NonZeroUsize::new(threads), || gemm(&a, &b));
        assert_eq!(run(1), run(4));

        struct Odd;
        impl Gf2mWideConfig<1> for Odd {
            const M: usize = 9;
            const MODULUS: [u64; 1] = [0x17f];
        }
        type OddField = Gf2mWide<1, Odd>;
        let n = structural_minimum(Odd::M);
        let a = FieldMatrix::from_row_major(
            n + 1,
            n,
            vec![OddField::from_u64(0x1a5); (n + 1) * n]
                .into_iter()
                .collect(),
        );
        let b = FieldMatrix::from_row_major(
            n,
            n + 3,
            vec![OddField::from_u64(0x17f); n * (n + 3)]
                .into_iter()
                .collect(),
        );
        let run =
            |threads| run_in_dedicated_parallel_pool(NonZeroUsize::new(threads), || gemm(&a, &b));
        assert_eq!(run(1), run(4));
    }
}
