//! Every per-cell GEMM loop consumes the structural tile pair of its shape.

#![cfg(feature = "test-support")]

use gf2_core::field::matrix::{
    gemm, gemm_axpy_into_view_diag_with_panel_threshold, gemm_axpy_into_view_with_panel_threshold,
    gemm_into_view_with_panel_threshold, observe_gemm, structural_gemm_tiles, FieldMatrix,
    GemmTileSite, UnitDiag,
};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::gfp::Fp;
use gf2_core::tuning;

// Canonical Mersenne storage keeps this fixture on the per-cell bodies.
type F = Fp<{ (1u64 << 61) - 1 }>;

fn fixture(rows: usize, cols: usize, salt: u64) -> FieldMatrix<F> {
    let mut matrix = FieldMatrix::zeros(rows, cols);
    for row in 0..rows {
        for col in 0..cols {
            let mixed = (salt ^ (row as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                .wrapping_add((col as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F));
            matrix.set(row, col, F::new(mixed >> 3));
        }
    }
    matrix
}

fn schoolbook(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    let mut out = FieldMatrix::zeros(a.rows(), b.cols());
    for i in 0..a.rows() {
        for j in 0..b.cols() {
            let mut acc = F::new(0);
            for t in 0..a.cols() {
                acc += a.get(i, t) * b.get(t, j);
            }
            out.set(i, j, acc);
        }
    }
    out
}

fn axpy(alpha: F, product: &FieldMatrix<F>, beta: F, addend: &FieldMatrix<F>) -> FieldMatrix<F> {
    let (rows, cols) = product.shape();
    let mut expected = FieldMatrix::zeros(rows, cols);
    for row in 0..rows {
        for col in 0..cols {
            expected.set(
                row,
                col,
                alpha * product.get(row, col) + beta * addend.get(row, col),
            );
        }
    }
    expected
}

/// Runs all seven per-cell sites on one shape, checks each result against
/// the schoolbook product and returns the tile pair each site observed.
fn run_every_site(m: usize, k: usize, n: usize) -> Vec<(GemmTileSite, (usize, usize))> {
    let a = fixture(m, k, 3);
    let b = fixture(k, n, 7);
    let c = fixture(m, n, 11);
    let product = schoolbook(&a, &b);
    let (alpha, beta) = (F::new(3), F::new(5));
    let one = F::new(1);
    let mut implicit_a = a.clone();
    for diagonal in 0..m.min(k) {
        implicit_a.set(diagonal, diagonal, one);
    }
    let a_t = a.transpose();
    let shape = format!("{m}x{k}x{n}");

    let ((), observation) = observe_gemm(|| {
        assert_eq!(gemm(&a, &b), product, "gemm {shape}");

        let mut into = FieldMatrix::zeros(m, n);
        gemm_into_view_with_panel_threshold(
            &a,
            &b,
            into.submat_mut(.., ..),
            PanelThreshold::Structural,
        );
        assert_eq!(into, product, "gemm_into_view {shape}");

        let mut fused = c.clone();
        gemm_axpy_into_view_with_panel_threshold(
            alpha,
            &a.submat(.., ..),
            &b.submat(.., ..),
            beta,
            fused.submat_mut(.., ..),
            PanelThreshold::Structural,
        );
        assert_eq!(fused, axpy(alpha, &product, beta, &c), "axpy {shape}");

        let mut diag = c.clone();
        gemm_axpy_into_view_diag_with_panel_threshold(
            UnitDiag::Implicit,
            alpha,
            &a,
            UnitDiag::Stored,
            &b,
            beta,
            diag.submat_mut(.., ..),
            PanelThreshold::Structural,
        );
        let implicit_product = schoolbook(&implicit_a, &b);
        assert_eq!(
            diag,
            axpy(alpha, &implicit_product, beta, &c),
            "diag {shape}"
        );

        let with_beta: FieldMatrix<F> = (&a * &b + &c).into();
        assert_eq!(with_beta, axpy(one, &product, one, &c), "A·B + C {shape}");

        let trans: FieldMatrix<F> = (a_t.t() * &b).into();
        assert_eq!(trans, product, "Aᵀ·B {shape}");

        let trans_beta: FieldMatrix<F> = (a_t.t() * &b + &c).into();
        assert_eq!(trans_beta, axpy(one, &product, one, &c), "Aᵀ·B + C {shape}");
    });
    observation
        .tiles()
        .into_iter()
        .map(|observed| (observed.site, (observed.row_tile, observed.col_tile)))
        .collect()
}

fn assert_structural(m: usize, k: usize, n: usize) {
    let expected = structural_gemm_tiles::<F>(m, k, n);
    let observed = run_every_site(m, k, n);
    assert_eq!(observed.len(), GemmTileSite::ALL.len(), "{m}x{k}x{n}");
    for (site, tiles) in observed {
        assert_eq!(tiles, expected, "{site:?} at {m}x{k}x{n}");
    }
}

/// The inner dimension at which the structural side is `side` on this host.
fn inner_for_side(side: usize) -> usize {
    tuning::host_caches().l2 / (4 * size_of::<F>() * side)
}

#[test]
fn every_site_takes_the_structural_pair_at_and_around_t() {
    let side = 8;
    let k = inner_for_side(side);
    let t = structural_gemm_tiles::<F>(usize::MAX, k, usize::MAX).0;
    assert!(t >= side, "k = {k} gives T = {t}");
    for (m, n) in [
        (t - 1, t + 1),
        (t, t),
        (t + 1, t - 1),
        (2 * t + 1, 2 * t - 1),
    ] {
        assert_structural(m, k, n);
    }
}

#[test]
fn every_site_takes_unit_tiles_when_one_row_fills_half_of_l2() {
    let k = inner_for_side(1) + 1;
    assert_eq!(
        structural_gemm_tiles::<F>(usize::MAX, k, usize::MAX),
        (1, 1)
    );
    assert_structural(3, k, 2);
}

#[test]
fn every_site_clamps_the_pair_to_small_dimensions() {
    let k = 9;
    assert_eq!(structural_gemm_tiles::<F>(5, k, 7), (5, 7));
    assert_structural(5, k, 7);
    assert_structural(1, k, 1);
}
