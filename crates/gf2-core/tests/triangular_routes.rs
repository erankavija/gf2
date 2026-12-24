//! Forced triangular leaves reach every triangular entry, and forced panels
//! every dense solve, with the result of the automatic route.

use gf2_core::bench_seed::field_matrix_from_seed;
use gf2_core::field::matrix::{FieldMatrix, MatView, MatViewMut};
use gf2_core::field::triangular::{
    last_effective_triangular_route, last_effective_trsm_panel_rows,
    reset_last_effective_triangular_route, reset_last_effective_trsm_panel_rows,
    take_packed_triangular_runs, triangular_route, trmm_lower, trmm_upper, trsm_lower, trsm_route,
    trsm_upper, trtri_lower, trtri_upper, trtrm, TriangularRoute, TrsmRoute,
    TRSM_BLOCKED_PANEL_SIZE,
};
use gf2_core::field::{ConstField, FieldIdentity, FieldVec, FiniteField, PlePanelLane};
use gf2_core::gf2m::{
    take_last_gf256_gemm_route, Gf2mElement, Gf2mField, Gf2mWide, Gf2mWideConfig,
};
use gf2_core::gfp::Fp;
use gf2_core::reference::{self, Routes, TriangularLeaf, TriangularPanel};
use std::num::NonZeroUsize;

const LEAVES: [usize; 3] = [2, 5, 16];

fn forced(leaf: usize) -> Routes {
    let leaf = TriangularLeaf::MaxDim(NonZeroUsize::new(leaf).unwrap());
    Routes::AUTOMATIC.with_triangular_leaf(leaf)
}

fn expected(order: usize, leaf: usize) -> Option<(usize, TriangularRoute)> {
    let route = if order <= leaf {
        TriangularRoute::BaseCase
    } else {
        TriangularRoute::Recursive
    };
    Some((leaf, route))
}

fn observed(run: impl FnOnce()) -> Option<(usize, TriangularRoute)> {
    reset_last_effective_triangular_route();
    run();
    last_effective_triangular_route()
}

type Solve<F> = fn(MatView<'_, F>, MatViewMut<'_, F>);
type ForcedSolve<F> = fn(Routes, MatView<'_, F>, MatViewMut<'_, F>);

fn solves<F: FiniteField>() -> [(Solve<F>, ForcedSolve<F>); 4] {
    [
        (trsm_upper, reference::trsm_upper),
        (trsm_lower, reference::trsm_lower),
        (trmm_upper, reference::trmm_upper),
        (trmm_lower, reference::trmm_lower),
    ]
}

/// A dense matrix with a unit diagonal, whose triangles are both invertible.
fn unit_diagonal<F: ConstField + FieldIdentity>(n: usize) -> FieldMatrix<F> {
    let mut a = field_matrix_from_seed(&F::zero(), n, n, 0x744 + n as u64);
    for i in 0..n {
        a.set(i, i, F::one());
    }
    a
}

fn check<F: ConstField + FieldIdentity>() {
    take_packed_triangular_runs();
    for leaf in LEAVES {
        for n in [leaf, leaf + 1, 33] {
            let a = unit_diagonal::<F>(n);
            for cols in [1, 3] {
                let b = field_matrix_from_seed(&F::zero(), n, cols, 0x926 + n as u64);
                for (automatic, force) in solves::<F>() {
                    let (mut want, mut got) = (b.clone(), b.clone());
                    automatic(a.submat(.., ..), want.submat_mut(.., ..));
                    let route =
                        observed(|| force(forced(leaf), a.submat(.., ..), got.submat_mut(.., ..)));
                    assert_eq!(route, expected(n, leaf), "order {n}");
                    assert_eq!(got, want, "order {n}, leaf {leaf}");
                }
            }
            let (mut want, mut got) = (a.clone(), a.clone());
            trtri_upper(want.submat_mut(.., ..));
            let route = observed(|| reference::trtri_upper(forced(leaf), got.submat_mut(.., ..)));
            assert_eq!((route, &got), (expected(n, leaf), &want), "order {n}");

            let (mut want, mut got) = (a.clone(), a.clone());
            trtri_lower(want.submat_mut(.., ..));
            let route = observed(|| reference::trtri_lower(forced(leaf), got.submat_mut(.., ..)));
            assert_eq!((route, &got), (expected(n, leaf), &want), "order {n}");

            let mut want = FieldMatrix::new(n, n, F::zero());
            for i in 0..n {
                want.row_mut(i)[..i].clone_from_slice(&a.row(i)[..i]);
            }
            let mut got = want.clone();
            trtrm(want.submat_mut(.., ..), a.submat(.., ..));
            let route = observed(|| {
                reference::trtrm(forced(leaf), got.submat_mut(.., ..), a.submat(.., ..))
            });
            assert_eq!((route, &got), (expected(n, leaf), &want), "order {n}");
        }
    }
    assert_eq!(
        take_packed_triangular_runs(),
        0,
        "packed rows serve runtime fields only"
    );
}

#[test]
fn forced_leaves_preserve_every_triangular_result() {
    check::<Fp<7>>();
    check::<Fp<65521>>();
    check::<Gf2mWide<1, Quartic>>();
}

#[test]
fn automatic_leaf_bounds_the_reported_route() {
    let a = FieldMatrix::<Fp<7>>::identity(33);
    let mut b = a.clone();
    let (leaf, _) = observed(|| trsm_upper(a.submat(.., ..), b.submat_mut(.., ..))).unwrap();
    reset_last_effective_triangular_route();
    assert_eq!(triangular_route(leaf), TriangularRoute::BaseCase);
    assert_eq!(triangular_route(leaf + 1), TriangularRoute::Recursive);
    assert_eq!(last_effective_triangular_route(), None);
}

struct Quartic;
impl Gf2mWideConfig<1> for Quartic {
    const M: usize = 4;
    const MODULUS: [u64; 1] = [3];
}

#[test]
fn quartic_solves_widen_only_the_automatic_leaf() {
    type F = Gf2mWide<1, Quartic>;
    let a = FieldMatrix::<F>::identity(9);
    let mut b = a.clone();
    let (leaf, route) = observed(|| trsm_upper(a.submat(.., ..), b.submat_mut(.., ..))).unwrap();
    if F::simd_ple_panel_lane(None) == Some(PlePanelLane::Byte) {
        assert!(leaf >= 9);
        assert_eq!(route, TriangularRoute::BaseCase);
    } else {
        assert_eq!(route, triangular_route(9));
        assert_eq!(triangular_route(leaf), TriangularRoute::BaseCase);
        assert_eq!(triangular_route(leaf + 1), TriangularRoute::Recursive);
    }
    let route =
        observed(|| reference::trsm_upper(forced(2), a.submat(.., ..), b.submat_mut(.., ..)));
    assert_eq!(route, expected(9, 2));
    assert_eq!(a, b);
}

fn packs_bytes() -> bool {
    Gf2mElement::simd_ple_panel_lane(Some(&Gf2mField::gf256().one())).is_some()
}

fn bytes(rows: usize, cols: usize) -> FieldMatrix<Gf2mElement> {
    let field = Gf2mField::gf256();
    let entry = |i: usize| field.element((i / cols * 31 + i % cols * 17) as u64 % 254 + 2);
    FieldMatrix::from_row_major(rows, cols, (0..rows * cols).map(entry).collect())
}

/// Runtime-field operations, whose automatic routes for one column, a few and
/// packed rows of many differ. A forced leaf below the order selects the
/// recursion in all three. Among packed rows, only the recursion runs a product.
#[test]
fn forced_leaves_bound_direct_columns_and_packed_rows() {
    for leaf in LEAVES {
        for n in [leaf, leaf + 1] {
            let (a, all) = (bytes(n, n), bytes(n, 65));
            for (automatic, force) in solves() {
                let mut whole = all.clone();
                automatic(a.submat(.., ..), whole.submat_mut(.., ..));
                for cols in [1, 3, 64] {
                    let want = whole.submat(.., 0..cols).to_owned();
                    let mut got = all.submat(.., 0..cols).to_owned();
                    take_last_gf256_gemm_route();
                    let route =
                        observed(|| force(forced(leaf), a.submat(.., ..), got.submat_mut(.., ..)));
                    let product = take_last_gf256_gemm_route().is_some();
                    assert_eq!(route, expected(n, leaf), "{cols} columns");
                    assert_eq!(got, want, "order {n}, {cols} columns");
                    // Smaller orders stay below the volume of packed rows.
                    if (leaf, cols) == (16, 64) {
                        assert_eq!(product, packs_bytes() && n > leaf, "order {n}");
                    }

                    let mut direct = all.submat(.., 0..cols).to_owned();
                    automatic(a.submat(.., ..), direct.submat_mut(.., ..));
                    assert_eq!(direct, want, "order {n}, {cols} columns");
                }
            }
        }
    }
}

/// Blocks of the forced leaf run whole, and larger ones are divided by a
/// product. The update between the blocks stays below the product's volume.
#[test]
fn forced_leaves_divide_the_blocks_of_packed_solves() {
    type Blocked<F> = fn(Routes, MatView<'_, F>, MatViewMut<'_, F>, usize);
    let leaf = 16;
    for (block, divided) in [(leaf, false), (leaf + 1, true)] {
        let n = block + 1;
        let a = bytes(n, n);
        for (solve, blocked) in [
            (
                trsm_lower as Solve<Gf2mElement>,
                reference::trsm_lower_blocked as Blocked<Gf2mElement>,
            ),
            (trsm_upper, reference::trsm_upper_blocked),
        ] {
            let mut want = bytes(n, 64);
            solve(a.submat(.., ..), want.submat_mut(.., ..));
            let mut got = bytes(n, 64);
            take_last_gf256_gemm_route();
            take_packed_triangular_runs();
            blocked(
                forced(leaf),
                a.submat(.., ..),
                got.submat_mut(.., ..),
                block,
            );
            let product = take_last_gf256_gemm_route().is_some();
            assert_eq!(product, packs_bytes() && divided, "blocks of {block}");
            assert_eq!(take_packed_triangular_runs(), usize::from(packs_bytes()));
            assert_eq!(got, want, "blocks of {block}");
        }
    }
}

fn panels(run: impl FnOnce()) -> Option<usize> {
    reset_last_effective_trsm_panel_rows();
    run();
    last_effective_trsm_panel_rows()
}

/// Each dense solve observes its panel at the blocked callee, where the field
/// has a classical whole-matrix kernel.
fn check_panels<F: FiniteField>(entry: impl Fn(u64) -> F) {
    let capable = entry(1)
        .gemm_capability_for(Routes::AUTOMATIC, 0, 0, 0)
        .classical;
    let one = entry(1).one_like();
    for rows in [3, 16, usize::MAX] {
        let rows = NonZeroUsize::new(rows).unwrap();
        let choice = Routes::AUTOMATIC.with_triangular_panel(TriangularPanel::Rows(rows));
        for n in [2, 3, 15, 16, 17, 65] {
            // A unit lower triangle in reversed row order.
            let mut a = FieldMatrix::new(n, n, one.zero_like());
            for i in 0..n {
                for j in 0..i {
                    a.set(n - 1 - i, j, entry((31 * i + 7 * j * j + 3) as u64));
                }
                a.set(n - 1 - i, i, one.clone());
            }
            let held = a.clone().ple();
            let expected = (capable && n >= rows.get()).then_some(rows.get());
            for cols in [1, 3] {
                let cells = (0..n * cols).map(|i| entry((i * i + 5) as u64)).collect();
                let b = FieldMatrix::from_row_major(n, cols, cells);
                let want = a.solve_batch(&b);
                assert!(want.is_some());
                let observed = panels(|| assert_eq!(choice.on(&a).solve_batch(&b), want));
                assert_eq!(observed, expected, "order {n}, {cols} columns");
                let observed = panels(|| assert_eq!(choice.on(&held).solve_batch(&b), want));
                assert_eq!(observed, expected, "order {n}, {cols} columns, held");
                let observed = panels(|| {
                    assert_eq!(choice.on(&held).solve_batch_quiet_for_test(&b), want);
                });
                assert_eq!(observed, None);
                if cols == 1 {
                    let b: FieldVec<F> = (0..n).map(|i| b.get(i, 0)).collect();
                    let want = held.solve(&b);
                    let observed = panels(|| assert_eq!(choice.on(&held).solve(&b), want));
                    assert_eq!(observed, expected, "order {n}, one vector");
                }
            }
            assert_eq!(choice.on(&held).inv(), held.inv());
        }
    }
}

#[test]
fn forced_panels_reach_every_dense_solve() {
    check_panels(Fp::<7>::new);
    check_panels(Fp::<251>::new);
    check_panels(Fp::<65521>::new);
    check_panels(|v| Gf2mWide::<1, Quartic>::new([v & 15]));
    let field = Gf2mField::gf256();
    check_panels(move |v| field.element(v % 255 + 1));
}

#[test]
fn automatic_panel_bounds_the_reported_route() {
    let panel = TRSM_BLOCKED_PANEL_SIZE;
    assert_eq!(trsm_route(panel - 1), TrsmRoute::Recursive);
    assert_eq!(trsm_route(panel), TrsmRoute::Blocked);
    for (n, expected) in [(panel - 1, None), (panel, Some(panel))] {
        let a = FieldMatrix::<Fp<251>>::identity(n);
        let observed = panels(|| assert_eq!(a.solve_batch(&a).as_ref(), Some(&a)));
        let capable = Fp::<251>::gemm_capability(Routes::AUTOMATIC, 0, 0, 0).classical;
        assert_eq!(observed, expected.filter(|_| capable));
    }
}
