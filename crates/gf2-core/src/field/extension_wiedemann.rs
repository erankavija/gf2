//! Extension-field scalar Wiedemann minimal polynomial for `n × n` `Fp<P>`
//! matrices with `P ≤ n`: [`try_extension_wiedemann_fp`] projects Krylov vectors
//! from an extension of degree `k` with `P^k > n` onto base-field component
//! sequences. The matrix and the recovered polynomial stay over the base field.

use crate::field::charpoly::{berlekamp_massey, poly_annihilates_a_lasvegas, poly_lcm, splitmix64};
use crate::field::matrix::FieldMatrix;
use crate::field::poly::FieldPoly;
use crate::field::resources::ResourceMarker;
use crate::field::vec::FieldVec;
use crate::field::FiniteField;
use crate::gfp::Fp;
use crate::reference::Routes;

// The embedded matrix has zero `α`-components, so
// `embed(A) · (v_0 + v_1·u) = (A·v_0) + (A·v_1)·u`: an extension matvec is `k`
// base-field matvecs on the pre-packed base matrix.

/// Pre-packed base matrix wrapper carried alongside the original matrix.
/// Owns the packed cache so multiple matvecs in a row reuse it.
struct PackedBaseMatrix<'a, F: FiniteField> {
    a: &'a FieldMatrix<F>,
    rows: usize,
    cols: usize,
    packed: Option<Box<dyn crate::field::matrix::PackedMatvec<F> + 'a>>,
}

impl<'a, F: FiniteField> PackedBaseMatrix<'a, F> {
    fn new(a: &'a FieldMatrix<F>) -> Self {
        let (rows, cols) = a.shape();
        let packed = if rows > 0 && cols > 0 {
            F::try_prepack_matvec(a.as_data_slice(), rows, cols)
        } else {
            None
        };
        Self {
            a,
            rows,
            cols,
            packed,
        }
    }

    /// In-place matvec into a caller-owned buffer, reused across the Krylov
    /// chain.
    fn matvec_into(&self, x: &[F], y: &mut [F]) {
        debug_assert_eq!(x.len(), self.cols);
        debug_assert_eq!(y.len(), self.rows);
        if let Some(packed) = self.packed.as_ref() {
            packed.matvec(x, y);
            return;
        }
        let xv: FieldVec<F> = x.iter().cloned().collect();
        let yv = self.a.matvec(&xv);
        y[..self.rows].clone_from_slice(&yv.as_slice()[..self.rows]);
    }
}

/// Quadratic-extension state vector stored as two parallel base-field
/// component arrays.
struct QuadVec<F: FiniteField> {
    c0: Vec<F>,
    c1: Vec<F>,
}

impl<F: FiniteField> QuadVec<F> {
    fn zeros(n: usize, zero: &F) -> Self {
        Self {
            c0: vec![zero.clone(); n],
            c1: vec![zero.clone(); n],
        }
    }
}

/// Cubic-extension state vector stored as three parallel base-field
/// component arrays.
struct CubicVec<F: FiniteField> {
    c0: Vec<F>,
    c1: Vec<F>,
    c2: Vec<F>,
}

impl<F: FiniteField> CubicVec<F> {
    fn zeros(n: usize, zero: &F) -> Self {
        Self {
            c0: vec![zero.clone(); n],
            c1: vec![zero.clone(); n],
            c2: vec![zero.clone(); n],
        }
    }
}

/// Quadratic-extension Wiedemann attempt against an embedded matrix `A`.
///
/// A base-field projection vector `v` (with `v.c1 = 0`) yields two base
/// scalar sequences from one Krylov chain of length `2n + 1`:
///
/// * `s0_k = ⟨v.c0, (A^k u).c0⟩`
/// * `s1_k = ⟨v.c0, (A^k u).c1⟩`
///
/// Berlekamp-Massey on each gives a base-field divisor of `minpoly(A)`; the
/// result is their LCM, or `None` when its degree exceeds `n`.
fn wiedemann_attempt_quadratic<F: FiniteField>(
    pa: &PackedBaseMatrix<'_, F>,
    seed: u64,
) -> Option<FieldPoly<F>> {
    let n = pa.rows;
    debug_assert!(n >= 2);
    let zero: F = pa.a.get(0, 0).zero_like();
    let one: F = zero.one_like();

    let u = gen_quad_random_vec::<F>(n, &zero, &one, seed);
    let v_c0 = gen_base_random_vec::<F>(n, &zero, &one, seed.wrapping_add(0x100));

    // One Krylov chain feeds both sequences; `cur` / `next` ping-pong to avoid
    // per-step allocation.
    let seq_len = 2 * n + 1;
    let mut s0: Vec<F> = Vec::with_capacity(seq_len);
    let mut s1: Vec<F> = Vec::with_capacity(seq_len);
    let mut cur = u;
    let mut next = QuadVec::<F>::zeros(n, &zero);
    for _ in 0..seq_len {
        s0.push(dot_product_slices(&v_c0, &cur.c0, &zero));
        s1.push(dot_product_slices(&v_c0, &cur.c1, &zero));
        pa.matvec_into(&cur.c0, &mut next.c0);
        pa.matvec_into(&cur.c1, &mut next.c1);
        std::mem::swap(&mut cur, &mut next);
    }

    // A degree-`n` divisor of the minimal polynomial is the minimal polynomial,
    // so the second BM and the LCM are skipped.
    let p0 = berlekamp_massey(&s0);
    if p0.degree() == Some(n) {
        return Some(p0);
    }
    let p1 = berlekamp_massey(&s1);
    let candidate = poly_lcm(&p0, &p1);
    let d = candidate.degree()?;
    if d > n {
        return None;
    }
    Some(candidate)
}

/// Cubic-extension Wiedemann attempt against an embedded matrix `A`: the
/// three-sequence form of [`wiedemann_attempt_quadratic`].
fn wiedemann_attempt_cubic<F: FiniteField>(
    pa: &PackedBaseMatrix<'_, F>,
    seed: u64,
) -> Option<FieldPoly<F>> {
    let n = pa.rows;
    debug_assert!(n >= 2);
    let zero: F = pa.a.get(0, 0).zero_like();
    let one: F = zero.one_like();

    let u = gen_cubic_random_vec::<F>(n, &zero, &one, seed);
    let v_c0 = gen_base_random_vec::<F>(n, &zero, &one, seed.wrapping_add(0x100));

    let seq_len = 2 * n + 1;
    let mut s0: Vec<F> = Vec::with_capacity(seq_len);
    let mut s1: Vec<F> = Vec::with_capacity(seq_len);
    let mut s2: Vec<F> = Vec::with_capacity(seq_len);
    let mut cur = u;
    let mut next = CubicVec::<F>::zeros(n, &zero);
    for _ in 0..seq_len {
        s0.push(dot_product_slices(&v_c0, &cur.c0, &zero));
        s1.push(dot_product_slices(&v_c0, &cur.c1, &zero));
        s2.push(dot_product_slices(&v_c0, &cur.c2, &zero));
        pa.matvec_into(&cur.c0, &mut next.c0);
        pa.matvec_into(&cur.c1, &mut next.c1);
        pa.matvec_into(&cur.c2, &mut next.c2);
        std::mem::swap(&mut cur, &mut next);
    }

    // Degree-`n` early exits as in the quadratic case.
    let p0 = berlekamp_massey(&s0);
    if p0.degree() == Some(n) {
        return Some(p0);
    }
    let p1 = berlekamp_massey(&s1);
    let p01 = poly_lcm(&p0, &p1);
    if p01.degree() == Some(n) {
        return Some(p01);
    }
    let p2 = berlekamp_massey(&s2);
    let candidate = poly_lcm(&p01, &p2);
    let d = candidate.degree()?;
    if d > n {
        return None;
    }
    Some(candidate)
}

/// Seeded non-zero base-field vector.
fn gen_base_random_vec<F: FiniteField>(n: usize, zero: &F, one: &F, seed: u64) -> Vec<F> {
    let mut state = seed;
    let mut v: Vec<F> = vec![zero.clone(); n];
    for slot in v.iter_mut().take(n) {
        let count = (splitmix64(&mut state) & 0x3F) as u32;
        let mut acc = zero.clone();
        for _ in 0..count {
            acc += one.clone();
        }
        if (splitmix64(&mut state) & 1) == 1 {
            *slot = acc;
        }
    }
    if v.iter().all(|x| x.is_zero()) {
        v[0] = one.clone();
    }
    v
}

fn dot_product_slices<F: FiniteField>(a: &[F], b: &[F], zero: &F) -> F {
    debug_assert_eq!(a.len(), b.len());
    let mut acc = zero.clone();
    for i in 0..a.len() {
        acc += a[i].clone() * b[i].clone();
    }
    acc
}

/// Image of the integer `count` in `F`.
fn gen_base_element<F: FiniteField>(zero: &F, one: &F, count: u32) -> F {
    let mut acc = zero.clone();
    for _ in 0..count {
        acc += one.clone();
    }
    acc
}

fn gen_quad_random_vec<F: FiniteField>(n: usize, zero: &F, one: &F, seed: u64) -> QuadVec<F> {
    let mut state = seed;
    let mut v = QuadVec::<F>::zeros(n, zero);
    for i in 0..n {
        let c0 = gen_base_element(zero, one, (splitmix64(&mut state) & 0x3F) as u32);
        let c1 = gen_base_element(zero, one, (splitmix64(&mut state) & 0x3F) as u32);
        v.c0[i] = c0;
        v.c1[i] = c1;
    }
    if v.c0.iter().all(|x| x.is_zero()) && v.c1.iter().all(|x| x.is_zero()) {
        v.c0[0] = one.clone();
    }
    v
}

fn gen_cubic_random_vec<F: FiniteField>(n: usize, zero: &F, one: &F, seed: u64) -> CubicVec<F> {
    let mut state = seed;
    let mut v = CubicVec::<F>::zeros(n, zero);
    for i in 0..n {
        let c0 = gen_base_element(zero, one, (splitmix64(&mut state) & 0x3F) as u32);
        let c1 = gen_base_element(zero, one, (splitmix64(&mut state) & 0x3F) as u32);
        let c2 = gen_base_element(zero, one, (splitmix64(&mut state) & 0xFF) as u32);
        v.c0[i] = c0;
        v.c1[i] = c1;
        v.c2[i] = c2;
    }
    if v.c0.iter().all(|x| x.is_zero())
        && v.c1.iter().all(|x| x.is_zero())
        && v.c2.iter().all(|x| x.is_zero())
    {
        v.c0[0] = one.clone();
    }
    v
}

/// Tries the extension-field scalar Wiedemann path for a square `Fp<P>` matrix.
///
/// Selects the smallest supported extension degree `k` with `P ≤ n < P^k`:
/// degrees two and three for `P = 7` and degree two for `P = 251`. Returns the
/// base-field minimal polynomial when a component-projection candidate has degree
/// `n` or passes the annihilation check. Returns `None` when all attempts fail
/// or the extension path does not engage.
///
/// # Panics
///
/// May panic if the matrix is not square.
pub fn try_extension_wiedemann_fp<const P: u64, M: ResourceMarker>(
    a: &FieldMatrix<Fp<P, M>>,
) -> Option<FieldPoly<Fp<P, M>>> {
    try_extension_wiedemann_fp_dispatch(Routes::AUTOMATIC, a)
}

pub(crate) fn try_extension_wiedemann_fp_dispatch<const P: u64, M: ResourceMarker>(
    choice: Routes,
    a: &FieldMatrix<Fp<P, M>>,
) -> Option<FieldPoly<Fp<P, M>>> {
    match (P, a.rows()) {
        (7, 7..=48) | (251, 251..=63_000) => run_quadratic(choice, a),
        (7, 49..=342) => run_cubic(choice, a),
        _ => None,
    }
}

fn run_quadratic<const P: u64, M: ResourceMarker>(
    choice: Routes,
    a: &FieldMatrix<Fp<P, M>>,
) -> Option<FieldPoly<Fp<P, M>>> {
    run_attempts(
        choice,
        a,
        0x6C92_6DE0_E3DA_DDA1,
        wiedemann_attempt_quadratic,
    )
}

fn run_cubic<const P: u64, M: ResourceMarker>(
    choice: Routes,
    a: &FieldMatrix<Fp<P, M>>,
) -> Option<FieldPoly<Fp<P, M>>> {
    run_attempts(choice, a, 0x6C92_6DE0_E3DA_DDA2, wiedemann_attempt_cubic)
}

/// Each candidate is a monic base-field divisor of the minimal polynomial. Degree
/// `n` establishes equality directly. Smaller divisors undergo a separate
/// annihilation check for each retry.
fn run_attempts<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    seed: u64,
    attempt: impl Fn(&PackedBaseMatrix<'_, F>, u64) -> Option<FieldPoly<F>>,
) -> Option<FieldPoly<F>> {
    const MAX_ATTEMPTS: u64 = 4;
    let pa = PackedBaseMatrix::new(a);
    for retry in 0..MAX_ATTEMPTS {
        let attempt_seed = seed.wrapping_add(retry);
        let Some(candidate) = attempt(&pa, attempt_seed) else {
            continue;
        };
        if candidate.degree() == Some(pa.rows)
            || poly_annihilates_a_lasvegas(choice, &candidate, a, attempt_seed.wrapping_add(0xA1))
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfp::Fp;

    #[test]
    fn test_extension_wiedemann_engages_fp7_large_n() {
        let n = 128;
        let a = make_random_fp::<7>(n, 0xC0FF_EE07);
        let mp =
            try_extension_wiedemann_fp::<7, _>(&a).expect("extension Wiedemann should succeed");
        let d = mp.degree().expect("non-zero polynomial");
        assert!(d <= n, "minpoly degree {} exceeds n={}", d, n);
        assert!(
            mp.leading_coeff().unwrap().is_one(),
            "minpoly should be monic"
        );
        assert!(
            poly_annihilates_a_lasvegas(Routes::AUTOMATIC, &mp, &a, 0xDEAD_BEEF),
            "extension Wiedemann result must annihilate A"
        );
    }

    /// n = 251 is the smallest size the `Fp<251>` gate `n >= q` admits.
    #[test]
    fn test_extension_wiedemann_engages_fp251_at_q_threshold() {
        let n = 251;
        let a = make_random_fp::<251>(n, 0xC0FF_EEFB);
        let mp =
            try_extension_wiedemann_fp::<251, _>(&a).expect("extension Wiedemann should succeed");
        let d = mp.degree().expect("non-zero polynomial");
        assert!(d <= n);
        assert!(mp.leading_coeff().unwrap().is_one());
        assert!(poly_annihilates_a_lasvegas(
            Routes::AUTOMATIC,
            &mp,
            &a,
            0xDEAD_BEEF
        ));
    }

    #[test]
    fn test_extension_wiedemann_below_gate_returns_none() {
        for n in [2usize, 3, 6] {
            let a7 = make_random_fp::<7>(n, 0xAAAA);
            assert!(
                try_extension_wiedemann_fp::<7, _>(&a7).is_none(),
                "Fp<7> n={} should be below gate (n < q = 7)",
                n
            );
        }
        for n in [2usize, 16, 64, 128, 250] {
            let a251 = make_random_fp::<251>(n, 0xBBBB);
            assert!(
                try_extension_wiedemann_fp::<251, _>(&a251).is_none(),
                "Fp<251> n={} should be below gate (n < q = 251)",
                n
            );
        }
    }

    /// Engages for `Fp<7>` n=64 (q=7 ≤ 64 and 7^3 = 343 > 64).
    #[test]
    fn test_extension_wiedemann_engages_fp7_n64() {
        let n = 64;
        let a = make_random_fp::<7>(n, 0xCAFEBABE);
        let mp =
            try_extension_wiedemann_fp::<7, _>(&a).expect("Fp<7> n=64 must engage extension path");
        let d = mp.degree().expect("non-zero polynomial");
        assert!(d <= n, "minpoly degree {} exceeds n={}", d, n);
        assert!(poly_annihilates_a_lasvegas(
            Routes::AUTOMATIC,
            &mp,
            &a,
            0xDEAD_BEEF
        ));
    }

    /// Engages for `Fp<7>` n=10 (q=7 ≤ 10 and 7^2 = 49 > 10) through the
    /// quadratic branch, which serves n ≤ 48.
    #[test]
    fn test_extension_wiedemann_engages_fp7_n10_quadratic() {
        let n = 10;
        let a = make_random_fp::<7>(n, 0xC0FFEE);
        let mp = try_extension_wiedemann_fp::<7, _>(&a)
            .expect("Fp<7> n=10 must engage extension quadratic path");
        let d = mp.degree().expect("non-zero polynomial");
        assert!(d <= n, "minpoly degree {} exceeds n={}", d, n);
        assert!(poly_annihilates_a_lasvegas(
            Routes::AUTOMATIC,
            &mp,
            &a,
            0xDEAD_BEEF
        ));
    }

    /// Adversarial Jordan-block correctness over the base field: J_3(2) ⊕ J_2(0)
    /// over `Fp<7>`. minpoly = (x − 2)^3 · x^2 of degree 5.
    ///
    /// Tests the *internal* engagement helpers (bypassing the public
    /// engagement gate) so we can exercise the algorithm at small `n`.
    #[test]
    fn test_extension_jordan_adversarial_fp7() {
        let n = 5;
        let mut a = FieldMatrix::<Fp<7>>::zeros(n, n);
        // J_3(2): block at rows 0..3.
        a.set(0, 0, Fp::<7>::new(2));
        a.set(1, 1, Fp::<7>::new(2));
        a.set(2, 2, Fp::<7>::new(2));
        a.set(0, 1, Fp::<7>::new(1));
        a.set(1, 2, Fp::<7>::new(1));
        // J_2(0): block at rows 3..5.
        a.set(3, 4, Fp::<7>::new(1));

        let mp_via_dispatch = a.minpoly();
        if let Some(mp) = run_quadratic(Routes::AUTOMATIC, &a) {
            assert!(
                poly_annihilates_a_lasvegas(Routes::AUTOMATIC, &mp, &a, 0xCAFE),
                "adversarial Jordan extension minpoly must annihilate A"
            );
            assert_eq!(
                mp, mp_via_dispatch,
                "extension Wiedemann must match public minpoly when engaged",
            );
        }
        assert_eq!(
            mp_via_dispatch.degree(),
            Some(5),
            "(x-2)^3 · x^2 has degree 5"
        );
    }

    /// Bypasses the public gate so the algorithm runs at small `n`.
    #[test]
    fn test_extension_random_cross_check_fp7() {
        for n in [2usize, 3, 5, 8, 16] {
            for seed in [1u64, 17, 42, 1000] {
                let a = make_random_fp::<7>(n, seed);
                let dispatch_mp = a.minpoly();
                if let Some(ext_mp) = run_quadratic(Routes::AUTOMATIC, &a) {
                    assert_returned_poly_is_consistent_divisor::<7>(
                        &ext_mp,
                        &dispatch_mp,
                        &a,
                        "quadratic Fp<7>",
                        n,
                        seed,
                    );
                }
                if let Some(ext_mp) = run_cubic(Routes::AUTOMATIC, &a) {
                    assert_returned_poly_is_consistent_divisor::<7>(
                        &ext_mp,
                        &dispatch_mp,
                        &a,
                        "cubic Fp<7>",
                        n,
                        seed,
                    );
                }
            }
        }
    }

    #[test]
    fn test_extension_random_cross_check_fp251() {
        for n in [2usize, 3, 5, 8, 16] {
            for seed in [1u64, 17, 42, 1000] {
                let a = make_random_fp::<251>(n, seed);
                let dispatch_mp = a.minpoly();
                if let Some(ext_mp) = run_quadratic(Routes::AUTOMATIC, &a) {
                    assert_returned_poly_is_consistent_divisor::<251>(
                        &ext_mp,
                        &dispatch_mp,
                        &a,
                        "quadratic Fp<251>",
                        n,
                        seed,
                    );
                }
            }
        }
    }

    fn assert_returned_poly_is_consistent_divisor<const P: u64>(
        ext_mp: &FieldPoly<Fp<P>>,
        dispatch_mp: &FieldPoly<Fp<P>>,
        a: &FieldMatrix<Fp<P>>,
        label: &str,
        n: usize,
        seed: u64,
    ) {
        let pa = ext_mp.eval_at_matrix(a);
        let zero = Fp::<P>::new(0);
        for i in 0..n {
            for j in 0..n {
                assert_eq!(
                    pa.get(i, j),
                    zero,
                    "{}: p(A) non-zero at ({},{}) for n={} seed={} (poly {:?})",
                    label,
                    i,
                    j,
                    n,
                    seed,
                    ext_mp,
                );
            }
        }
        let (_q, r) = dispatch_mp.div_rem(ext_mp);
        assert!(
            r.is_zero(),
            "{}: extension result does not divide dispatcher minpoly for n={} seed={} \
             (extension {:?}, dispatch {:?})",
            label,
            n,
            seed,
            ext_mp,
            dispatch_mp,
        );
    }

    #[test]
    fn test_quadratic_projection_fp7_random() {
        let n = 16;
        let a = make_random_fp::<7>(n, 0x1234_5678);
        let mp = run_quadratic(Routes::AUTOMATIC, &a).expect("must engage at n=16");
        let dispatch_mp = a.minpoly();
        assert_eq!(mp, dispatch_mp);
        let zero = Fp::<7>::new(0);
        let pa = mp.eval_at_matrix(&a);
        for i in 0..n {
            for j in 0..n {
                assert_eq!(pa.get(i, j), zero, "p(A) must vanish at ({},{})", i, j);
            }
        }
    }

    #[test]
    fn test_quadratic_projection_fp251_random() {
        let n = 16;
        let a = make_random_fp::<251>(n, 0xDEAD_BEEF);
        let mp = run_quadratic(Routes::AUTOMATIC, &a).expect("must engage at n=16");
        let dispatch_mp = a.minpoly();
        assert_eq!(mp, dispatch_mp);
        let zero = Fp::<251>::new(0);
        let pa = mp.eval_at_matrix(&a);
        for i in 0..n {
            for j in 0..n {
                assert_eq!(pa.get(i, j), zero);
            }
        }
    }

    #[test]
    fn extension_projections_recover_base_scalar_minpoly() {
        use crate::field::extension::FieldExtension;
        use crate::field::FiniteFieldExt;
        use crate::gfpn::QuotientField;

        let zero = Fp::<7>::new(0);
        let one = Fp::<7>::new(1);
        let minus_three = Fp::<7>::new(4);
        // In either extension defined by x^k - 3, the generator's kth power
        // is 3. The scalar matrix therefore has minimal polynomial x - 3.
        for (k, n) in [(2, 7), (3, 49)] {
            let mut modulus = vec![zero; k + 1];
            modulus[0] = minus_three;
            modulus[k] = one;
            let field = QuotientField::new(zero, FieldPoly::new(modulus)).unwrap();
            let scalar = field
                .restrict(&field.indeterminate().pow(k as u64))
                .unwrap();
            let mut a = FieldMatrix::zeros(n, n);
            for i in 0..n {
                a.set(i, i, scalar);
            }
            let expected = FieldPoly::new(vec![minus_three, one]);
            assert_eq!(
                try_extension_wiedemann_fp(&a).as_ref(),
                Some(&expected),
                "extension degree {k}"
            );
            let routes = crate::reference::Routes::AUTOMATIC
                .with_byte_prime_kernel(crate::reference::BytePrimeKernel::PortableRegisterBlock);
            assert_eq!(
                Fp::<7>::try_extension_wiedemann_minpoly(routes, &a).as_ref(),
                Some(&expected)
            );
            assert_eq!(routes.on(&a).minpoly(), expected);
        }
    }

    fn make_random_fp<const P: u64>(n: usize, seed: u64) -> FieldMatrix<Fp<P>> {
        let mut state = seed;
        let mut next = || {
            let mut z = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            state = z;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let mut a = FieldMatrix::<Fp<P>>::zeros(n, n);
        for i in 0..n {
            for j in 0..n {
                a.set(i, j, Fp::<P>::new(next() % P));
            }
        }
        a
    }
}
