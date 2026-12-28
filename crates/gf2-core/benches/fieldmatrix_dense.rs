//! Single-call dense driver for the paired reference window.
//! Set `GF2_DENSE_COMPARE_GF256=1` for the three GF(2^8) elimination arms and
//! the `construct` cell; without it the driver's default arms are unchanged.
//! `GF2_DENSE_ARM_ROTATION=R` starts the arms at position `R mod 3`, so a
//! caller alternates which arm runs first across rounds.
//! `GF2_DENSE_SWAP_HEAVY=1` zeroes the top-left quadrant of a prime-field
//! input, so each of the first `N/2` pivots of first-nonzero elimination
//! swaps a row from the top half below. Its rows read `swap-heavy` in place
//! of `uniform`.
//! A smoke run of `trtri-upper` or `trtri-lower` prints the operand and exits
//! with status 4 if the result is wrong.
//! `--d37 list` prints the operation and field of every kind of guard cell, and
//! `--d37 result` in place of a call count prints the result of one call.
//! `--from-pool` after the call count makes the calls from a pool worker.
//! In a `runtime-…-pair` cell the second operand belongs to a separately
//! constructed equal field. In a `runtime-…-mixed` cell the entries of the
//! second operand alternate between the handle of the first operand and that of
//! a separately constructed equal field.
//! `quotient-49` and `quotient-961` are GF(7^2) and GF(31^2) as compile-time
//! quotients, in the presentations of `experiments/gfpn-compare`.
//! `runtime-49` and `runtime-961` are the same fields as runtime quotients by
//! `x^2 + 1`.
//! `ple-solve` times the solve of one vector alone; `solve` includes the
//! factorization. Zeros in a vector of at most `SHORT` entries become ones.
//! `gemm-axpy`, `gemm-into-view` and `operator` also take a shape `MxKxN` as N,
//! and `trsm-upper`, `trsm-lower` and `sparse-matmat` take `MxMxN` for `N`
//! dense columns. `trsm-lower` uses a stored unit diagonal.
//! `winograd` takes the leaf order or twice that order for one split.
//! The leaf is 64 for the sextic `tower-31` and 256 for the quartic `tower-5`.
//! Its result prints the prime coordinates of each entry.
//! `sparse-rref` has three entries per row and `sparse-rref-six` has six.
//! `--d37 result` of either also checks a singular operand against the
//! dense elimination.
//! A `gemm-axpy` cell takes the per-cell route: every run checks the volume
//! rule, and `--d37 result` with gf2-core's `test-support` checks the route
//! that ran.

#[path = "common/d37.rs"]
mod d37;

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

#[path = "common/seed.rs"]
mod seed;
use gf2_core::bench_seed::{
    field_matrix_from_seed, fp_matrix_from_seed, fp_vec_from_seed, gf2m_wide_1_matrix_from_seed,
    gf2m_wide_1_vec_from_seed,
};
use gf2_core::field::expr::Evaluate;
use gf2_core::field::matrix::{
    gemm, gemm_axpy_into_view_diag_with_panel_threshold, gemm_axpy_into_view_with_panel_threshold,
    gemm_axpy_route, gemm_into_view_with_panel_threshold, FieldMatrix, GemmAxpyRoute, UnitDiag,
};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::field::sparse_matrix::SpFieldMatrix;
use gf2_core::field::triangular::{
    trmm_upper, trsm_lower, trsm_upper, trtri_lower, trtri_upper, trtrm,
};
use gf2_core::field::winograd::gemm_winograd_with_threshold;
use gf2_core::field::{
    ConstField, FieldIdentity, FieldPoly, FieldVec, FiniteField, FlatPresentation, FlatShape,
};
use gf2_core::gf2m::{
    DvbT2Degree16, Gf256, Gf2mByte, Gf2mElement, Gf2mField, Gf2mWide, Gf2mWideConfig, Poly11d,
};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientElement,
    QuotientField,
};
use gf2_core::matrix::BitMatrix;
use gf2_core::rng::splitmix64;
use gf2_core::tuning::{
    self, CompiledProfileProvenance, CoreSelectors, CoreTuning, GemmSelectors, PreparedEnvelope,
    ProfileId,
};
use seed::splitmix_bits;

const RHS_SALT: u64 = 0xDEADBEEFCAFEBABE;
/// The native drivers draw the second product operand from this seed salt.
const PRODUCT_SALT: u64 = 0x1111_1111_1111_1111;
/// Pairs seed 17 with 41 as in @/issue/1ef14481.
const WINOGRAD_SALT: u64 = 17 ^ 41;
/// Element operations per timed call of a repeated operation, which keep the
/// timer cost negligible. An operation above this work runs once.
const REPEATED_WORK: usize = 1 << 16;
/// Entries per row of a sparse operand.
const ROW_WEIGHT: usize = 4;
/// Equal diagonal blocks of the `minpoly-low` operand, which bound the degree
/// of its minimal polynomial by `n / LOW_DEGREE_BLOCKS`. The order `n` is a
/// multiple of it. A degree below `n` makes `minpoly` certify its candidate
/// against a basis of the whole space.
const LOW_DEGREE_BLOCKS: usize = 4;
/// The columns of a sparse operand come from this seed salt.
const COLUMN_SALT: u64 = 0x2222_2222_2222_2222;
/// The matrix that an in-place product updates comes from this seed salt.
const OUTPUT_SALT: u64 = 0x3333_3333_3333_3333;
/// Vectors and polynomials up to this length hold no zero, which would
/// otherwise decide what the cell measures.
const SHORT: usize = 8;
/// Exit status of a smoke run whose triangular inverse is wrong.
const WRONG_INVERSE: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Pluq,
    Ref,
    Rref,
    RrefWithTransform,
    Invert,
    Solve,
    Charpoly,
    Minpoly,
    Fgemm,
    /// Builds and drops the input matrix; valid only with `GF2_DENSE_COMPARE_GF256=1`.
    Construct,
    TrtriUpper,
    TrtriLower,
    TrsmUpper,
    TrmmUpper,
    Trtrm,
    Dot,
    Axpy,
    /// Inverts each entry of a vector.
    Inverse,
    PolyMul,
    /// Divides `2n` coefficients by `n`.
    PolyDivrem,
    /// The lazy expression `A * B + A`.
    MulAdd,
    /// The lazy expression `A + A * B`.
    AddMul,
    /// The lazy expression `A * alpha + B * beta`.
    Combine,
    /// The lazy expression `A^T * B`.
    TransMul,
    Scale,
    /// `FieldVec::simd_dot`.
    SimdDot,
    SparseMatvec,
    SparseTmatvec,
    SparseMatmul,
    /// Multiplies a sparse matrix by a dense one.
    SparseMatmat,
    /// Eliminates a sparse matrix with this many entries per row, one of them
    /// on the diagonal.
    SparseRref(usize),
    /// Solves one system from a factorization made in the setup.
    PleSolve,
    /// The lazy expression `A + B`.
    MatAdd,
    MatAddAssign,
    PolyAdd,
    /// `C += alpha * A * U`, where the diagonal of `U` is an implicit one.
    DiagUpdate,
    /// `trsm_lower` with a stored unit diagonal and one right-hand side. Each
    /// solve in one timed call takes the solution of the one before.
    TrsmLowerVec,
    /// The product of a dense matrix and a vector.
    Matvec,
    /// The minimal polynomial of a matrix of [`LOW_DEGREE_BLOCKS`] equal
    /// diagonal blocks, conjugated by a dense matrix.
    MinpolyLow,
    /// `C -= A * B` through the per-cell route of the AXPY update.
    GemmAxpy,
    /// Writes `A * B` over `C`.
    GemmIntoView,
    /// `&a * &b` over `BitMatrix`.
    BitOperator,
    Winograd,
    TrsmLower,
}

/// Fields of the guard cells; `prime` stands for a decimal modulus.
const RUNTIME: &[&str] = &["runtime-0x11d", "runtime-0x1002d"];
const RUNTIME_PAIR: &[&str] = &["runtime-0x11d", "runtime-0x1002d", "runtime-0x11d-pair"];
const RUNTIME_QUOTIENT: &[&str] = &["runtime-49", "runtime-961"];
const BINARY: &[&str] = &["2"];
const COMPILED: &[&str] = &["prime", "0x11d"];
const ELIMINATED: &[&str] = &[
    "prime",
    "0x11d",
    "byte-0x11d",
    "runtime-0x11d",
    "runtime-0x1002d",
];
const PRIME_RUNTIME: &[&str] = &["prime", "runtime-0x11d", "runtime-0x1002d"];

/// An operation, its command-line name, the seed salt of its second operand
/// and the fields of its guard cells.
type Entry = (
    Operation,
    &'static str,
    Option<u64>,
    &'static [&'static str],
);

/// Operations of the driver's own cells.
#[rustfmt::skip]
const OPERATIONS: &[Entry] = &[
    (Operation::Pluq, "pluq", None, ELIMINATED),
    (Operation::Ref, "ref", None, &[]),
    (Operation::Rref, "rref", None, ELIMINATED),
    (Operation::RrefWithTransform, "rref-with-transform", None, &[]),
    (Operation::Invert, "invert", None,
        &["prime", "0x11d", "runtime-0x11d", "runtime-0x1002d"]),
    (Operation::Solve, "solve", Some(RHS_SALT),
        &["prime", "byte-0x11d", "runtime-0x11d", "runtime-0x1002d"]),
    (Operation::Charpoly, "charpoly", None, &["prime", "2"]),
    (Operation::Minpoly, "minpoly", None, &["prime", "2"]),
    (Operation::Fgemm, "fgemm", Some(PRODUCT_SALT),
        &["prime", "runtime-0x11d", "runtime-0x1002d", "runtime-0x11d-pair", "byte-0x11d", "byte-0x25"]),
    (Operation::Construct, "construct", None, &[]),
];

/// Operations whose cells exist only under `--d37`, apart from the smoke
/// runs of a triangular inverse.
#[rustfmt::skip]
const GUARD_OPERATIONS: &[Entry] = &[
    (Operation::TrtriUpper, "trtri-upper", None, COMPILED),
    (Operation::TrtriLower, "trtri-lower", None, COMPILED),
    (Operation::TrsmUpper, "trsm-upper", Some(PRODUCT_SALT),
        &["prime", "runtime-0x11d", "runtime-0x1002d", "byte-0x11d"]),
    (Operation::TrmmUpper, "trmm-upper", Some(PRODUCT_SALT), RUNTIME),
    (Operation::Trtrm, "trtrm", Some(PRODUCT_SALT), PRIME_RUNTIME),
    (Operation::Dot, "dot", Some(PRODUCT_SALT), RUNTIME_PAIR),
    (Operation::Axpy, "axpy", Some(PRODUCT_SALT), RUNTIME_PAIR),
    (Operation::Inverse, "inverse", None, &["byte-0x11d"]),
    (Operation::PolyMul, "poly-mul", Some(PRODUCT_SALT),
        &["runtime-0x11d", "runtime-0x1002d", "byte-0x11d"]),
    (Operation::PolyDivrem, "poly-divrem", Some(PRODUCT_SALT), RUNTIME),
    (Operation::MulAdd, "mul-add", Some(PRODUCT_SALT), PRIME_RUNTIME),
    (Operation::AddMul, "add-mul", Some(PRODUCT_SALT), PRIME_RUNTIME),
    (Operation::Combine, "combine", Some(PRODUCT_SALT), PRIME_RUNTIME),
    (Operation::TransMul, "trans-mul", Some(PRODUCT_SALT), &["byte-0x11d"]),
    (Operation::Scale, "scale", None, RUNTIME),
    (Operation::SimdDot, "simd-dot", Some(PRODUCT_SALT), RUNTIME_PAIR),
    (Operation::SparseMatvec, "sparse-matvec", Some(PRODUCT_SALT),
        &["runtime-0x11d", "runtime-0x1002d", "runtime-0x11d-pair", "runtime-0x11d-mixed",
            "quotient-49", "quotient-961"]),
    (Operation::SparseMatmat, "sparse-matmat", Some(PRODUCT_SALT),
        &["quotient-49", "quotient-961", "runtime-0x11d", "byte-0x11d"]),
    (Operation::SparseRref(3), "sparse-rref", None, &["prime", "runtime-49", "runtime-961"]),
    (Operation::SparseRref(6), "sparse-rref-six", None, &["prime"]),
    (Operation::PleSolve, "ple-solve", Some(RHS_SALT), RUNTIME_QUOTIENT),
    (Operation::SparseTmatvec, "sparse-tmatvec", Some(PRODUCT_SALT), RUNTIME),
    (Operation::SparseMatmul, "sparse-matmul", Some(PRODUCT_SALT),
        &["runtime-0x11d", "runtime-0x1002d", "quotient-961"]),
    (Operation::MatAdd, "mat-add", Some(PRODUCT_SALT), RUNTIME),
    (Operation::MatAddAssign, "mat-add-assign", Some(PRODUCT_SALT), RUNTIME_PAIR),
    (Operation::PolyAdd, "poly-add", Some(PRODUCT_SALT), RUNTIME),
    (Operation::DiagUpdate, "diag-update", Some(PRODUCT_SALT), RUNTIME),
    (Operation::TrsmLowerVec, "trsm-lower-vec", Some(PRODUCT_SALT), RUNTIME),
    (Operation::Matvec, "matvec", Some(PRODUCT_SALT), &["prime"]),
    (Operation::MinpolyLow, "minpoly-low", Some(PRODUCT_SALT), &["prime"]),
    (Operation::GemmAxpy, "gemm-axpy", Some(PRODUCT_SALT), &["prime"]),
    (Operation::GemmIntoView, "gemm-into-view", Some(PRODUCT_SALT), &["prime"]),
    (Operation::BitOperator, "operator", Some(PRODUCT_SALT), BINARY),
    (Operation::Winograd, "winograd", Some(WINOGRAD_SALT), &["tower-31", "tower-5"]),
    (Operation::TrsmLower, "trsm-lower", Some(PRODUCT_SALT),
        &["prime", "runtime-0x11d", "byte-0x11d", "0x13"]),
];

fn operations() -> impl Iterator<Item = &'static Entry> {
    OPERATIONS.iter().chain(GUARD_OPERATIONS)
}

/// Prints the operation and field of every kind of guard cell.
fn list_guard_cells() -> ExitCode {
    for (_, token, _, fields) in operations() {
        for field in *fields {
            println!("{token} {field}");
        }
    }
    ExitCode::SUCCESS
}

impl Operation {
    fn parse(token: &str) -> Option<Self> {
        operations()
            .find(|entry| entry.1 == token)
            .map(|entry| entry.0)
    }

    fn entry(self) -> &'static Entry {
        operations().find(|entry| entry.0 == self).unwrap()
    }

    fn is_triangular_inverse(self) -> bool {
        matches!(self, Self::TrtriUpper | Self::TrtriLower)
    }

    /// The element operations of one call, for the operations that
    /// `Cell::repeated` runs.
    fn repeated_work(self, [n, _, cols]: [usize; 3]) -> Option<usize> {
        match self {
            Self::Dot | Self::Axpy | Self::Scale | Self::SimdDot | Self::PolyAdd => Some(n),
            Self::SparseMatvec | Self::SparseTmatvec => Some(ROW_WEIGHT * n),
            Self::SparseMatmul => Some(ROW_WEIGHT * ROW_WEIGHT * n),
            Self::SparseMatmat => Some(ROW_WEIGHT * cols * n),
            Self::MatAdd | Self::MatAddAssign | Self::PolyMul | Self::Matvec | Self::PleSolve => {
                Some(n * n)
            }
            // Counts output entries, so that the products of one timed call
            // write into the same matrix.
            Self::TransMul => Some(n * n),
            // The dense elimination bounds the fill-in.
            Self::SparseRref(_) => Some(n * n * n),
            // Makes the repeat count odd at orders 8 and 64. A unit triangle
            // over GF(2^m) has a power of two as its multiplicative order, so
            // an even chain of solves could return its input.
            Self::TrsmLowerVec => Some((n + 1) * (n + 1)),
            Self::TrsmUpper | Self::TrsmLower => Some(n * n * cols),
            Self::Fgemm | Self::DiagUpdate => Some(n * n * n),
            _ => None,
        }
    }

    fn guard_only(self) -> bool {
        GUARD_OPERATIONS.iter().any(|entry| entry.0 == self)
    }

    fn guard_accepts(self, field: &str) -> bool {
        let prime = field != "2" && field.parse::<u64>().is_ok();
        self.entry()
            .3
            .contains(&if prime { "prime" } else { field })
    }

    fn takes_shape(self, [m, k, _]: [usize; 3]) -> bool {
        match self {
            Self::GemmAxpy | Self::GemmIntoView | Self::BitOperator => true,
            Self::TrsmUpper | Self::TrsmLower | Self::SparseMatmat => m == k,
            _ => false,
        }
    }

    /// The salt of the second operand's seed.
    fn second_operand(self) -> Option<u64> {
        self.entry().2
    }
}

/// Which handles of one runtime field the operands of a cell carry.
#[derive(Clone, Copy, PartialEq)]
enum Handles {
    /// All entries share one handle.
    Shared,
    /// The second operand carries a separately constructed handle.
    Pair,
    /// Neighbouring entries of the second operand carry different handles.
    Mixed,
}

struct Cell<'a> {
    operation: Operation,
    token: &'a str,
    order: usize,
    /// The product shape, `[order; 3]` unless the operation takes another.
    shape: [usize; 3],
    seed: u64,
    smoke: bool,
    guard: Option<d37::Request>,
    /// Times the drop of the consumed input and the produced result, for the
    /// comparison arms.
    timed_drops: bool,
    swap_heavy: bool,
}

fn dump(values: impl IntoIterator<Item = u64>) {
    for (i, value) in values.into_iter().enumerate() {
        if i > 0 {
            print!(" ");
        }
        print!("{value}");
    }
    println!();
}

fn dump_matrix<F: FiniteField>(matrix: &FieldMatrix<F>, residue: impl Fn(F) -> u64) {
    dump((0..matrix.rows()).flat_map(|row| {
        let residue = &residue;
        (0..matrix.cols()).map(move |col| residue(matrix.get(row, col)))
    }));
}

fn zeros_to_one<F: FiniteField>(
    matrix: &mut FieldMatrix<F>,
    selected: impl Fn(usize, usize) -> bool,
) {
    let one = matrix.get(0, 0).one_like();
    for row in 0..matrix.rows() {
        for (col, value) in matrix.row_mut(row).iter_mut().enumerate() {
            if selected(row, col) && value.is_zero() {
                *value = one.clone();
            }
        }
    }
}

fn short_filled<F: FiniteField>(
    fill: impl Fn(usize, usize, u64) -> FieldMatrix<F>,
    len: usize,
    seed: u64,
) -> FieldVec<F> {
    let mut entries = fill(1, len, seed);
    if len <= SHORT {
        zeros_to_one(&mut entries, |_, _| true);
    }
    entries.row(0).to_vec().into()
}

/// Fills the coefficients of a polynomial of degree `len - 1`.
fn short_poly<F: FiniteField>(
    fill: impl Fn(usize, usize, u64) -> FieldMatrix<F>,
    len: usize,
    seed: u64,
) -> FieldPoly<F> {
    let mut coefficients: Vec<F> = short_filled(fill, len, seed).into();
    let leading = coefficients.last_mut().unwrap();
    if leading.is_zero() {
        *leading = leading.one_like();
    }
    FieldPoly::new(coefficients)
}

/// Draws the two coefficients of each entry in succession, constant first.
fn quadratic_fill<const P: u64, F: FiniteField>(
    element: impl Fn([Fp<P>; 2]) -> F,
) -> impl Fn(usize, usize, u64) -> FieldMatrix<F> {
    move |rows, cols, seed| {
        let coefficients = entries(&fp_matrix_from_seed::<P>(rows, 2 * cols, seed));
        let (pairs, _) = coefficients.as_chunks::<2>();
        FieldMatrix::from_row_major(rows, cols, pairs.iter().map(|&x| element(x)).collect())
    }
}

fn quadratic_residue<const P: u64>(coefficients: &[Fp<P>]) -> u64 {
    coefficients[0].value() + P * coefficients[1].value()
}

/// Compares the sparse with the dense elimination after the last quarter of the
/// rows of `source` repeats the first. A nonsingular operand reduces to the
/// identity whatever its values are.
fn check_singular_rref<F: FiniteField>(source: &SpFieldMatrix<F>) {
    let mut dense = source.to_dense();
    let n = dense.rows();
    for row in 0..n.div_ceil(4) {
        let repeated = dense.row(row).to_vec();
        dense.row_mut(n - 1 - row).clone_from_slice(&repeated);
    }
    let sparse = SpFieldMatrix::from_dense(&dense);
    assert!(
        sparse.rref().to_dense() == dense.rref().0,
        "sparse and dense elimination differ"
    );
}

fn entries<F: FiniteField>(matrix: &FieldMatrix<F>) -> Vec<F> {
    (0..matrix.rows())
        .flat_map(|row| matrix.row(row).to_vec())
        .collect()
}

/// The first entry that is neither zero nor one.
fn scalar<F: FiniteField>(entries: &[F]) -> F {
    let nontrivial = entries.iter().find(|x| !x.is_zero() && !x.is_one());
    nontrivial.expect("a nontrivial entry").clone()
}

/// Sends every AXPY update of this process to the per-cell route.
fn install_per_cell_axpy([m, k, n]: [usize; 3]) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = GemmSelectors::new(usize::MAX);
    let id = ProfileId::parse("d37-per-cell-axpy").unwrap();
    let prepared =
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CoreTuning::from_selectors(selectors))
            .unwrap()
            .build()
            .unwrap();
    tuning::install(prepared).expect("no tuning is resolved before the operands");
    assert_eq!(gemm_axpy_route(m, k, n), GemmAxpyRoute::PerCell);
}

/// Runs `Cell::repeated` with the operation written into the timing loop.
///
/// The loop body holds the only call of the library operation, so an operation
/// the library lets inline is inlined there as in a caller's loop, and the cell
/// times it in that form. `--d37 result` takes its result from the same loop.
/// The operands, the state and the result are opaque in every repetition, so
/// no length is known at compile time and no work leaves the loop. The result
/// is dropped in the timed interval.
macro_rules! repeated {
    ($cell:expr, $inputs:expr, $setup:expr, $state:expr,
     |$operands:pat_param, $slot:pat_param| $call:expr, $values:expr, $residue:expr $(,)?) => {
        $cell.repeated(
            $inputs,
            $setup,
            $state,
            |operands, state, mut repeats| loop {
                let ($operands, $slot) = (black_box(operands), black_box(&mut *state));
                let result = black_box($call);
                repeats -= 1;
                if repeats == 0 {
                    break result;
                }
            },
            $values,
            $residue,
        )
    };
}

impl Cell<'_> {
    /// Fills every zero on the diagonal and opposite the inverted triangle, so
    /// that an inverse reading those opposite entries gives a wrong result.
    fn triangular_inverse_operand<F: FiniteField>(&self, matrix: &mut FieldMatrix<F>) {
        match self.operation {
            Operation::TrtriUpper => zeros_to_one(matrix, |row, col| row >= col),
            _ => zeros_to_one(matrix, |row, col| row <= col),
        }
    }

    /// Clones the operand now and inverts the clone when called.
    fn triangular_inverse<F: FiniteField>(
        &self,
        source: &FieldMatrix<F>,
    ) -> impl FnOnce() -> Option<FieldMatrix<F>> {
        let mut inverse = source.clone();
        let upper = self.operation == Operation::TrtriUpper;
        move || {
            if upper {
                trtri_upper(inverse.submat_mut(.., ..));
            } else {
                trtri_lower(inverse.submat_mut(.., ..));
            }
            Some(inverse)
        }
    }

    /// Checks two consecutive calls against the inverse of the clean triangle.
    fn check_triangular_inverse<F: FiniteField>(&self, source: &FieldMatrix<F>) -> ExitCode {
        let upper = self.operation == Operation::TrtriUpper;
        let inside = |row: usize, col: usize| if upper { row <= col } else { row >= col };
        let (zero, one) = (source.get(0, 0).zero_like(), source.get(0, 0).one_like());
        let cells = || (0..self.order).flat_map(|row| (0..self.order).map(move |col| (row, col)));
        let clean = |matrix: &FieldMatrix<F>| {
            let mut triangle = matrix.clone();
            for (row, col) in cells().filter(|&(row, col)| !inside(row, col)) {
                triangle.set(row, col, zero.clone());
            }
            triangle
        };
        let correct = (0..2).all(|_| {
            let inverse = self.triangular_inverse(source)().expect("inverse");
            let product = gemm(&clean(source), &clean(&inverse));
            cells().all(|(row, col)| {
                product.get(row, col)
                    == if row == col {
                        one.clone()
                    } else {
                        zero.clone()
                    }
                    && (inside(row, col) || inverse.get(row, col) == source.get(row, col))
            })
        });
        if correct {
            ExitCode::SUCCESS
        } else {
            eprintln!("result differs from the inverse of the clean triangle");
            ExitCode::from(WRONG_INVERSE)
        }
    }

    fn measure<T>(
        &self,
        label: &str,
        operation: impl FnOnce() -> Option<T>,
        emit: impl FnOnce(T),
    ) -> ExitCode {
        self.measure_held(label, (), |_| operation(), |result, _| emit(result))
    }

    /// Times `operation` on `held`. With `timed_drops` outside smoke mode the
    /// timer also covers the drop of `held` and of the result.
    fn measure_held<H, T>(
        &self,
        label: &str,
        held: H,
        operation: impl FnOnce(&mut Option<H>) -> Option<T>,
        emit: impl FnOnce(T, Option<H>),
    ) -> ExitCode {
        let mut held = Some(held);
        let start = Instant::now();
        let result = black_box(operation(&mut held));
        let (found, ns, emit_args) = if self.timed_drops && !self.smoke {
            drop(held);
            let found = result.is_some();
            drop(result);
            (found, start.elapsed().as_nanos(), None)
        } else {
            let ns = start.elapsed().as_nanos();
            (result.is_some(), ns, result.map(|r| (r, held)))
        };
        if !found {
            eprintln!("seeded uniform input is singular");
            return ExitCode::from(3);
        }
        if self.smoke {
            let (result, held) = emit_args.expect("result of a smoke run");
            emit(result, held);
        } else {
            let Self {
                token, order, seed, ..
            } = self;
            let side = *order as f64;
            let work = match self.operation {
                Operation::Minpoly => side.powi(4),
                Operation::Fgemm => 2.0 * side.powi(3),
                Operation::Construct => side.powi(2),
                _ => side.powi(3),
            };
            let throughput = work * 1e9 / ns as f64;
            let input = if self.swap_heavy {
                "swap-heavy"
            } else {
                "uniform"
            };
            println!(
                "gf2,{token},{label},{order},{order},{order},{input},{seed},{ns},{throughput}"
            );
        }
        ExitCode::SUCCESS
    }

    fn field<F: FiniteField>(
        &self,
        label: &str,
        mut matrix: FieldMatrix<F>,
        fill_vector: impl Fn(usize, u64) -> FieldVec<F>,
        residue: impl Fn(F) -> u64 + Copy,
    ) -> ExitCode {
        if self.operation.is_triangular_inverse() {
            self.triangular_inverse_operand(&mut matrix);
            dump_matrix(&matrix, residue);
            return self.check_triangular_inverse(&matrix);
        }
        if self.smoke {
            dump_matrix(&matrix, residue);
        }
        match self.operation {
            Operation::Pluq => {
                let source = self.smoke.then(|| matrix.clone());
                self.measure_held(
                    label,
                    matrix,
                    |held| Some(held.take().expect("held input").ple()),
                    |factors, _| {
                        let rank = factors.rank();
                        let (permutation, lower, echelon) = factors.into_factors();
                        assert_eq!(
                            gemm(&permutation.apply(&lower), &echelon),
                            source.expect("smoke input"),
                            "wrong PLE factorization"
                        );
                        dump([rank as u64]);
                    },
                )
            }
            // NTL's `gauss` returns the echelon form and rank without a transform.
            Operation::Ref => self.measure_held(
                label,
                matrix,
                |held| Some(held.as_ref().expect("held input").echelon_form()),
                |(echelon, rank), matrix| {
                    let zero = matrix.expect("held input").get(0, 0).zero_like();
                    let nonzero = (0..echelon.rows())
                        .filter(|&row| echelon.row(row).iter().any(|value| *value != zero))
                        .count();
                    assert_eq!(nonzero, rank, "echelon rows differ from the rank");
                    dump_matrix(&echelon, residue);
                },
            ),
            Operation::RrefWithTransform => self.measure_held(
                label,
                matrix,
                |held| Some(held.as_ref().expect("held input").rref_with_transform()),
                |(transform, echelon), matrix| {
                    assert!(
                        gemm(&transform, &matrix.expect("held input")) == echelon,
                        "wrong echelon transform"
                    );
                    dump_matrix(&echelon, residue);
                },
            ),
            Operation::Rref => self.measure_held(
                label,
                matrix,
                |held| Some(held.as_ref().expect("held input").rref()),
                |(reduced, _), _| dump_matrix(&reduced, residue),
            ),
            Operation::Invert => self.measure_held(
                label,
                matrix,
                |held| held.as_ref().expect("held input").inv(),
                |inv, _| dump_matrix(&inv, residue),
            ),
            Operation::Solve => {
                let rhs = fill_vector(self.order, self.seed ^ RHS_SALT);
                if self.smoke {
                    dump(rhs.as_slice().iter().cloned().map(residue));
                }
                self.measure_held(
                    label,
                    matrix,
                    |held| held.as_ref().expect("held input").solve(&rhs),
                    |x, _| {
                        dump(x.as_slice().iter().cloned().map(residue));
                    },
                )
            }
            Operation::Charpoly | Operation::Minpoly => self.measure_held(
                label,
                matrix,
                |held| {
                    let matrix = held.as_ref().expect("held input");
                    Some(match self.operation {
                        Operation::Charpoly => matrix.charpoly(),
                        _ => matrix.minpoly(),
                    })
                },
                |poly, _| dump(poly.iter().cloned().map(residue)),
            ),
            _ => usage(),
        }
    }

    fn product<F: FiniteField>(
        &self,
        label: &str,
        a: FieldMatrix<F>,
        b: FieldMatrix<F>,
        residue: impl Fn(F) -> u64 + Copy,
    ) -> ExitCode {
        if self.smoke {
            dump_matrix(&a, residue);
            dump_matrix(&b, residue);
        }
        self.measure(
            label,
            || Some(gemm(&a, &b)),
            |product| dump_matrix(&product, residue),
        )
    }

    fn inputs(&self, carrier: &str) -> serde_json::Value {
        serde_json::json!({
            "selector": self.token, "carrier": carrier, "shape": self.shape,
            "seed_a": self.seed, "seed_b": self.seed_b(),
        })
    }

    fn seed_b(&self) -> Option<u64> {
        self.operation.second_operand().map(|salt| self.seed ^ salt)
    }

    /// Times enough repetitions in `calls` to reach `REPEATED_WORK`, or prints
    /// the `values` of one repetition. `calls` returns the last result;
    /// `repeated!` supplies it.
    #[allow(clippy::too_many_arguments)]
    fn repeated<P, S, T, F>(
        &self,
        inputs: serde_json::Value,
        setup: impl FnOnce() -> P,
        state: impl Fn(&P) -> S,
        calls: impl Fn(&P, &mut S, usize) -> T,
        values: impl FnOnce(T, S) -> Vec<F>,
        residue: impl Fn(F) -> u64,
    ) -> ExitCode {
        let request = self.guard.expect("guard request");
        if matches!(request, d37::Request::Result) {
            let operands = setup();
            let mut state = state(&operands);
            let result = calls(&operands, &mut state, 1);
            dump(values(result, state).into_iter().map(residue));
            return ExitCode::SUCCESS;
        }
        let work = self.operation.repeated_work(self.shape).unwrap();
        let repeats = (REPEATED_WORK / work).max(1);
        let scope = format!(
            "the operation {repeats} times, each with its result drop, \
             without setup and operand clones"
        );
        request.run_scoped(&scope, inputs, setup, |operands| {
            let mut state = state(operands);
            d37::timed(|| {
                drop(calls(operands, &mut state, repeats));
                Some(state)
            })
        })
    }

    /// Times one `call` on a `state` made before the timer starts and drops
    /// the result after it, or prints the `values` of one call.
    fn single<P, S, T, F>(
        &self,
        inputs: serde_json::Value,
        setup: impl FnOnce() -> P,
        state: impl Fn(&P) -> S,
        call: impl Fn(&P, S) -> Option<T>,
        values: impl FnOnce(T) -> Vec<F>,
        residue: impl Fn(F) -> u64,
    ) -> ExitCode {
        let request = self.guard.expect("guard request");
        if matches!(request, d37::Request::Result) {
            let operands = setup();
            let state = state(&operands);
            let Some(result) = call(&operands, state) else {
                eprintln!("seeded uniform input is singular");
                return ExitCode::from(3);
            };
            dump(values(result).into_iter().map(residue));
            return ExitCode::SUCCESS;
        }
        request.run(inputs, setup, |operands| {
            let state = state(operands);
            d37::timed(|| call(operands, state))
        })
    }

    /// Repeats the short operations of a runtime field or a quotient, and the
    /// sparse elimination of any field, within each timed call.
    /// `fill` takes the rows, the columns and the seed.
    fn guard_runtime<F: FiniteField>(
        &self,
        carrier: &str,
        fill: impl Fn(usize, usize, u64) -> FieldMatrix<F>,
        residue: impl Fn(F) -> u64,
    ) -> ExitCode {
        let n = self.order;
        let seed_b = self.seed_b();
        let inputs = self.inputs(carrier);
        let vector = |len, seed| short_filled(&fill, len, seed);
        let vectors = || (vector(n, self.seed), vector(n, seed_b.unwrap()));
        let matrices = || (fill(n, n, self.seed), fill(n, n, seed_b.unwrap()));
        // The same entry at every length.
        let factor = || scalar(fill(1, n.max(64), self.seed).row(0));
        let polys = || {
            let poly = |seed| short_poly(&fill, n, seed);
            (poly(self.seed), poly(seed_b.unwrap()))
        };
        let coefficients = |sum: FieldPoly<F>, ()| sum.iter().cloned().collect();
        let sparse_rows = |seed: u64, weight: usize, diagonal: bool| {
            let mut values = fill(n, weight, seed);
            zeros_to_one(&mut values, |_, _| true);
            let mut state = seed ^ COLUMN_SALT;
            let mut entries = Vec::with_capacity(n * weight);
            for row in 0..n {
                let mut columns = Vec::with_capacity(weight);
                while columns.len() < weight.min(n) {
                    let col = if diagonal && columns.is_empty() {
                        row
                    } else {
                        splitmix64(&mut state) as usize % n
                    };
                    if !columns.contains(&col) {
                        entries.push((row, col, values.get(row, columns.len())));
                        columns.push(col);
                    }
                }
            }
            SpFieldMatrix::from_coo(n, n, entries)
        };
        let sparse = |seed| sparse_rows(seed, ROW_WEIGHT, false);
        let applied = || (sparse(self.seed), vector(n, seed_b.unwrap()));
        match self.operation {
            Operation::Dot => repeated!(
                self,
                inputs,
                vectors,
                |_| (),
                |(x, y), _| x.dot(y),
                |dot, ()| vec![dot],
                residue,
            ),
            Operation::Axpy => repeated!(
                self,
                inputs,
                || (vectors(), factor()),
                |((_, y), _)| y.clone(),
                |((x, _), factor), sum| sum.axpy(factor, x),
                |(), sum| sum.into(),
                residue,
            ),
            Operation::TrsmLowerVec => repeated!(
                self,
                inputs,
                || {
                    let mut a = fill(n, n, self.seed);
                    let one = a.get(0, 0).one_like();
                    for i in 0..n {
                        a.set(i, i, one.clone());
                    }
                    (a, fill(n, 1, seed_b.unwrap()))
                },
                |(_, b)| b.clone(),
                |(a, _), x| trsm_lower(a.submat(.., ..), x.submat_mut(.., ..)),
                |(), x| entries(&x),
                residue,
            ),
            Operation::Scale => repeated!(
                self,
                inputs,
                || (vector(n, self.seed), factor()),
                |_| (),
                |(x, factor), _| x.scale(factor),
                |scaled, ()| scaled.into(),
                residue,
            ),
            Operation::SparseMatvec => repeated!(
                self,
                inputs,
                applied,
                |_| (),
                |(a, x), _| a.matvec(x),
                |y, ()| y.into(),
                residue,
            ),
            Operation::SparseTmatvec => repeated!(
                self,
                inputs,
                applied,
                |_| (),
                |(a, x), _| a.matvec_transpose(x),
                |y, ()| y.into(),
                residue,
            ),
            Operation::SparseMatmat => repeated!(
                self,
                inputs,
                || (sparse(self.seed), fill(n, self.shape[2], seed_b.unwrap())),
                |_| (),
                |(a, b), _| a.matmat(b),
                |product, ()| entries(&product),
                residue,
            ),
            Operation::SparseMatmul => repeated!(
                self,
                inputs,
                || (sparse(self.seed), sparse(seed_b.unwrap())),
                |_| (),
                |(a, b), _| a.matmul(b),
                |product, ()| entries(&product.to_dense()),
                residue,
            ),
            Operation::SparseRref(weight) => repeated!(
                self,
                inputs,
                || sparse_rows(self.seed, weight, true),
                |_| (),
                |a, _| a.rref(),
                |reduced, ()| {
                    check_singular_rref(&sparse_rows(self.seed, weight, true));
                    entries(&reduced.to_dense())
                },
                residue,
            ),
            Operation::PleSolve => repeated!(
                self,
                inputs,
                || {
                    let factors = fill(n, n, self.seed).ple();
                    assert_eq!(factors.rank(), n, "seeded uniform input is singular");
                    (factors, vector(n, seed_b.unwrap()))
                },
                |_| (),
                |(factors, x), _| factors.solve(x),
                |solution, ()| solution.expect("a nonsingular system").into(),
                residue,
            ),
            Operation::Fgemm => repeated!(
                self,
                inputs,
                matrices,
                |_| (),
                |(a, b), _| gemm(a, b),
                |product, ()| entries(&product),
                residue,
            ),
            Operation::MatAdd => repeated!(
                self,
                inputs,
                matrices,
                |(a, _)| a.clone(),
                |(a, b), sum| (a + b).evaluate_into(sum),
                |(), sum| entries(&sum),
                residue,
            ),
            Operation::MatAddAssign => repeated!(
                self,
                inputs,
                matrices,
                |(a, _)| a.clone(),
                |(_, b), sum| *sum += b,
                |(), sum| entries(&sum),
                residue,
            ),
            Operation::DiagUpdate => repeated!(
                self,
                inputs,
                || {
                    let alpha = factor();
                    let one = alpha.one_like();
                    (matrices(), alpha, one)
                },
                |((a, _), ..)| a.clone(),
                |((a, unit), alpha, one), sum| gemm_axpy_into_view_diag_with_panel_threshold(
                    UnitDiag::Stored,
                    alpha.clone(),
                    a,
                    UnitDiag::Implicit,
                    unit,
                    one.clone(),
                    sum.submat_mut(.., ..),
                    PanelThreshold::Structural,
                ),
                |(), sum| entries(&sum),
                residue,
            ),
            Operation::PolyAdd => repeated!(
                self,
                inputs,
                polys,
                |_| (),
                |(a, b), _| a + b,
                coefficients,
                residue,
            ),
            Operation::PolyMul => repeated!(
                self,
                inputs,
                polys,
                |_| (),
                |(a, b), _| a * b,
                coefficients,
                residue,
            ),
            _ => self.guard(carrier, fill, residue),
        }
    }

    /// Runs the operation once per timed call. Short matrix-vector products
    /// and lower solves repeat.
    fn guard<F: FiniteField>(
        &self,
        carrier: &str,
        fill: impl Fn(usize, usize, u64) -> FieldMatrix<F>,
        residue: impl Fn(F) -> u64,
    ) -> ExitCode {
        let (n, seed_b) = (self.order, self.seed_b());
        let inputs = self.inputs(carrier);
        let matrix = || fill(n, n, self.seed);
        let matrices = || (matrix(), fill(n, n, seed_b.unwrap()));
        let poly = |len, seed| short_poly(&fill, len, seed);
        match self.operation {
            Operation::Pluq => self.single(
                inputs,
                matrix,
                |a| a.clone(),
                |_, input| Some(input.ple()),
                |factors| {
                    let (permutation, lower, echelon) = factors.into_factors();
                    [entries(&permutation.apply(&lower)), entries(&echelon)].concat()
                },
                residue,
            ),
            Operation::Rref => self.single(
                inputs,
                matrix,
                |_| (),
                |a, ()| Some(a.rref()),
                |(reduced, _)| entries(&reduced),
                residue,
            ),
            Operation::Invert => self.single(
                inputs,
                matrix,
                |_| (),
                |a, ()| a.inv(),
                |x| entries(&x),
                residue,
            ),
            Operation::Fgemm => self.single(
                inputs,
                matrices,
                |_| (),
                |(a, b), ()| Some(gemm(a, b)),
                |product| entries(&product),
                residue,
            ),
            Operation::Solve => self.single(
                inputs,
                || (matrix(), short_filled(&fill, n, seed_b.unwrap())),
                |_| (),
                |(a, rhs), ()| a.solve(rhs),
                |x| x.into(),
                residue,
            ),
            Operation::Charpoly | Operation::Minpoly => self.single(
                inputs,
                matrix,
                |_| (),
                |a, ()| {
                    Some(match self.operation {
                        Operation::Charpoly => a.charpoly(),
                        _ => a.minpoly(),
                    })
                },
                |polynomial| polynomial.iter().cloned().collect(),
                residue,
            ),
            Operation::MinpolyLow => self.single(
                inputs,
                || {
                    let side = n / LOW_DEGREE_BLOCKS;
                    let block = fill(side, side, self.seed);
                    let mut blocks = FieldMatrix::new(n, n, block.get(0, 0).zero_like());
                    for i in 0..n {
                        for j in (0..n).filter(|j| i / side == j / side) {
                            blocks.set(i, j, block.get(i % side, j % side));
                        }
                    }
                    let basis = fill(n, n, seed_b.unwrap());
                    let inverse = basis.inv()?;
                    Some(gemm(&gemm(&basis, &blocks), &inverse))
                },
                |_| (),
                // A singular basis leaves no operand.
                |a, ()| a.as_ref().map(FieldMatrix::minpoly),
                |polynomial| polynomial.iter().cloned().collect(),
                residue,
            ),
            Operation::Matvec => repeated!(
                self,
                inputs,
                || (matrix(), short_filled(&fill, n, seed_b.unwrap())),
                |_| (),
                |(a, x), _| a.matvec(x),
                |y, ()| y.into(),
                residue,
            ),
            Operation::Inverse => self.single(
                inputs,
                || {
                    let mut entries = fill(1, n, self.seed);
                    zeros_to_one(&mut entries, |_, _| true);
                    entries
                },
                |a| a.row(0).to_vec(),
                |_, mut values| {
                    for value in &mut values {
                        *value = black_box(&*value).inv()?;
                    }
                    Some(values)
                },
                |values| values,
                residue,
            ),
            Operation::PolyMul => self.single(
                inputs,
                || (poly(n, self.seed), poly(n, seed_b.unwrap())),
                |_| (),
                |(a, b), ()| Some(a * b),
                |product| product.iter().cloned().collect(),
                residue,
            ),
            Operation::PolyDivrem => self.single(
                inputs,
                || (poly(2 * n, self.seed), poly(n, seed_b.unwrap())),
                |_| (),
                |(a, b), ()| Some(a.div_rem(b)),
                |(quotient, remainder)| quotient.iter().chain(remainder.iter()).cloned().collect(),
                residue,
            ),
            Operation::TrtriUpper | Operation::TrtriLower => self.single(
                inputs,
                || {
                    let mut a = matrix();
                    self.triangular_inverse_operand(&mut a);
                    a
                },
                |a| self.triangular_inverse(a),
                |_, invert| invert(),
                |inverse| entries(&inverse),
                residue,
            ),
            Operation::TrsmUpper | Operation::TrmmUpper | Operation::Trtrm => self.single(
                inputs,
                || {
                    let (mut a, mut b) = (matrix(), fill(n, self.shape[2], seed_b.unwrap()));
                    if self.operation == Operation::Trtrm {
                        // `trtrm` requires zeros above the diagonal of L.
                        let zero = b.get(0, 0).zero_like();
                        for row in 0..n {
                            b.row_mut(row)[row + 1..].fill(zero.clone());
                        }
                    } else {
                        zeros_to_one(&mut a, |row, col| row == col);
                    }
                    (a, b)
                },
                |(_, b)| b.clone(),
                |(a, _), mut out| {
                    let (a, view) = (a.submat(.., ..), out.submat_mut(.., ..));
                    match self.operation {
                        Operation::TrsmUpper => trsm_upper(a, view),
                        Operation::TrmmUpper => trmm_upper(a, view),
                        _ => trtrm(view, a),
                    }
                    Some(out)
                },
                |out| entries(&out),
                residue,
            ),
            Operation::TrsmLower => repeated!(
                self,
                inputs,
                || {
                    let mut a = matrix();
                    let one = a.get(0, 0).one_like();
                    let zero = one.zero_like();
                    for row in 0..n {
                        let entries = a.row_mut(row);
                        entries[row] = one.clone();
                        entries[row + 1..].fill(zero.clone());
                    }
                    (a, fill(n, self.shape[2], seed_b.unwrap()))
                },
                |(_, b)| b.clone(),
                |(a, _), b| trsm_lower(a.submat(.., ..), b.submat_mut(.., ..)),
                |(), b| entries(&b),
                residue,
            ),
            Operation::MulAdd | Operation::AddMul => self.single(
                inputs,
                matrices,
                |(a, _)| a.clone(),
                |(a, b), mut out| {
                    match self.operation {
                        Operation::MulAdd => (a * b + a).evaluate_into(&mut out),
                        _ => (a + a * b).evaluate_into(&mut out),
                    }
                    Some(out)
                },
                |out| entries(&out),
                residue,
            ),
            Operation::TransMul => repeated!(
                self,
                inputs,
                matrices,
                |(a, _)| a.clone(),
                |(a, b), out| (a.t() * b).evaluate_into(out),
                |(), out| entries(&out),
                residue,
            ),
            Operation::Combine => self.single(
                inputs,
                matrices,
                |(a, b)| (scalar(a.row(0)), scalar(b.row(0)), a.clone()),
                |(a, b), (alpha, beta, mut out)| {
                    (a * alpha + b * beta).evaluate_into(&mut out);
                    Some(out)
                },
                |out| entries(&out),
                residue,
            ),
            Operation::GemmAxpy | Operation::GemmIntoView => {
                let [m, k, n] = self.shape;
                let axpy = self.operation == Operation::GemmAxpy;
                self.single(
                    inputs,
                    || {
                        if axpy {
                            install_per_cell_axpy(self.shape);
                        }
                        let (a, b) = (fill(m, k, self.seed), fill(k, n, seed_b.unwrap()));
                        (a, b, fill(m, n, self.seed ^ OUTPUT_SALT))
                    },
                    |(_, _, c)| c.clone(),
                    |(a, b, _), mut out| {
                        let (a, b) = (a.submat(.., ..), b.submat(.., ..));
                        let view = out.submat_mut(.., ..);
                        if axpy {
                            let one = a.get(0, 0).one_like();
                            gemm_axpy_into_view_with_panel_threshold(
                                -one.clone(),
                                &a,
                                &b,
                                one,
                                view,
                                PanelThreshold::Structural,
                            );
                        } else {
                            gemm_into_view_with_panel_threshold(
                                &a,
                                &b,
                                view,
                                PanelThreshold::Structural,
                            );
                        }
                        Some(out)
                    },
                    |out| {
                        #[cfg(feature = "test-support")]
                        if axpy {
                            assert_eq!(
                                gf2_core::field::matrix::last_gemm_axpy_dispatch_route(),
                                Some(GemmAxpyRoute::PerCell)
                            );
                        }
                        entries(&out)
                    },
                    residue,
                )
            }
            _ => usage(),
        }
    }

    /// Runs the `BitMatrix` operation once per timed call.
    fn guard_binary(&self) -> ExitCode {
        let inputs = self.inputs("BitMatrix");
        let [m, k, n] = self.shape;
        let matrix = || splitmix_bits(m, k, self.seed);
        let bits = |a: BitMatrix| {
            (0..a.rows())
                .flat_map(|row| a.row_words(row).to_vec())
                .collect()
        };
        match self.operation {
            Operation::BitOperator => self.single(
                inputs,
                || (matrix(), splitmix_bits(k, n, self.seed_b().unwrap())),
                |_| (),
                |(a, b), ()| Some(a * b),
                bits,
                |word: u64| word,
            ),
            Operation::Charpoly | Operation::Minpoly => self.single(
                inputs,
                matrix,
                |_| (),
                |a, ()| {
                    Some(match self.operation {
                        Operation::Charpoly => a.charpoly(),
                        _ => a.minpoly(),
                    })
                },
                |poly| poly.words().to_vec(),
                |word: u64| word,
            ),
            _ => usage(),
        }
    }

    fn prime<const P: u64>(&self, label: &str) -> ExitCode {
        if self.guard.is_some() {
            let (carrier, fill) = (format!("Fp<{P}>"), fp_matrix_from_seed::<P>);
            return if matches!(self.operation, Operation::SparseRref(_)) {
                self.guard_runtime(&carrier, fill, Fp::value)
            } else {
                self.guard(&carrier, fill, Fp::value)
            };
        }
        if matches!(self.operation, Operation::Fgemm) {
            return self.product(
                label,
                fp_matrix_from_seed::<P>(self.order, self.order, self.seed),
                fp_matrix_from_seed::<P>(self.order, self.order, self.seed ^ PRODUCT_SALT),
                Fp::value,
            );
        }
        let mut matrix = fp_matrix_from_seed::<P>(self.order, self.order, self.seed);
        if self.swap_heavy {
            let half = self.order / 2;
            for row in 0..half {
                matrix.row_mut(row)[..half].fill(Fp::new(0));
            }
        }
        self.field(label, matrix, fp_vec_from_seed::<P>, Fp::value)
    }

    fn winograd<F: ConstField + FieldIdentity>(&self, carrier: &str, leaf: usize) -> ExitCode {
        let n = self.order;
        if n != leaf && n != 2 * leaf {
            return usage();
        }
        let threshold = leaf + 1;
        self.single(
            self.inputs(carrier),
            || {
                let zero = F::zero();
                let matrix = |seed| field_matrix_from_seed(&zero, n, n, seed);
                (matrix(self.seed), matrix(self.seed_b().unwrap()))
            },
            |_| (),
            |(a, b), ()| Some(gemm_winograd_with_threshold(a, b, threshold)),
            |product| {
                let mut coordinates = Vec::new();
                let mut digits = Vec::new();
                for row in 0..product.rows() {
                    for entry in product.row(row) {
                        entry.write_prime_coords(&mut digits);
                        coordinates.extend_from_slice(&digits);
                    }
                }
                coordinates
            },
            |digit| digit,
        )
    }

    fn byte_extension<C: Gf2mWideConfig<1>>(&self, label: &str) -> ExitCode {
        let fill = |len, mut seed| {
            (0..len)
                .map(|_| Gf2mByte::<C>::new(splitmix64(&mut seed) as u8))
                .collect()
        };
        let matrix =
            |rows, cols, seed| FieldMatrix::from_row_major(rows, cols, fill(rows * cols, seed));
        let residue = |v: Gf2mByte<C>| u64::from(v.value());
        if self.guard.is_some() {
            let carrier = if C::M == 8 {
                "Gf2mByte<Poly11d>".to_owned()
            } else {
                format!("Gf2mByte<{:#x}>", (1 << C::M) | C::MODULUS[0])
            };
            if self.operation == Operation::TrsmUpper {
                let [n, _, cols] = self.shape;
                return repeated!(
                    self,
                    self.inputs(&carrier),
                    || {
                        let mut a = matrix(n, n, self.seed);
                        zeros_to_one(&mut a, |row, col| row == col);
                        (a, matrix(n, cols, self.seed_b().unwrap()))
                    },
                    |(_, b)| b.clone(),
                    |(a, _), b| trsm_upper(a.submat(.., ..), b.submat_mut(.., ..)),
                    |(), b| entries(&b),
                    residue,
                );
            }
            return if self.operation == Operation::SparseMatmat {
                self.guard_runtime(&carrier, matrix, residue)
            } else {
                self.guard(&carrier, matrix, residue)
            };
        }
        let matrix = |seed| matrix(self.order, self.order, seed);
        let a = matrix(self.seed);
        if matches!(self.operation, Operation::Fgemm) {
            return self.product(label, a, matrix(self.seed ^ PRODUCT_SALT), residue);
        }
        self.field(label, a, fill, residue)
    }

    fn extension<C: Gf2mWideConfig<1>>(&self, label: &str) -> ExitCode {
        if self.guard.is_some() {
            return self.guard(
                "Gf2mWide<1,Poly11d>",
                gf2m_wide_1_matrix_from_seed::<C>,
                |value| value.words()[0],
            );
        }
        self.field(
            label,
            gf2m_wide_1_matrix_from_seed::<C>(self.order, self.order, self.seed),
            gf2m_wide_1_vec_from_seed::<C>,
            |value| value.words()[0],
        )
    }

    fn quadratic<const P: u64, C: ConstQuotientConfig<2, BaseField = Fp<P>>>(&self) -> ExitCode {
        let [c0, c1] = C::MODULUS.map(Fp::value);
        self.guard_runtime(
            &format!("ConstQuotient<Fp<{P}>,[{c0},{c1}]>"),
            quadratic_fill(ConstQuotient::<2, C>::new),
            |x| quadratic_residue(x.coefficients()),
        )
    }

    fn runtime_quadratic<const P: u64>(&self) -> ExitCode {
        let modulus = FieldPoly::new([1, 0, 1].map(Fp::<P>::new).to_vec());
        let field = QuotientField::new(Fp::<P>::new(0), modulus).expect("an irreducible modulus");
        self.guard_runtime(
            &format!("QuotientField<Fp<{P}>,[1,0]>"),
            quadratic_fill(|x| field.element(x.to_vec()).unwrap()),
            |x: QuotientElement<Fp<P>>| quadratic_residue(x.coefficients()),
        )
    }

    fn runtime_extension(&self, modulus: u64, handles: Handles) -> ExitCode {
        let degree = modulus.ilog2();
        let first = Gf2mField::new(degree as usize, modulus);
        let second = if handles == Handles::Shared {
            first.clone()
        } else {
            Gf2mField::new(degree as usize, modulus)
        };
        let mask = (1 << degree) - 1;
        let fill = |rows, cols, mut seed| {
            // The seed tells the operands apart.
            let fields = if seed == self.seed {
                [&first, &first]
            } else if handles == Handles::Mixed {
                [&first, &second]
            } else {
                [&second, &second]
            };
            let entries = (0..rows * cols)
                .map(|i| fields[i % 2].element(splitmix64(&mut seed) & mask))
                .collect();
            FieldMatrix::from_row_major(rows, cols, entries)
        };
        let suffix = match handles {
            Handles::Shared => "",
            Handles::Pair => " pair",
            Handles::Mixed => " mixed",
        };
        let carrier = format!("Gf2mField<{modulus:#x}>{suffix}");
        let residue = |v: Gf2mElement| v.value();
        if self.operation == Operation::SimdDot {
            let vector = |seed| short_filled(fill, self.order, seed);
            return repeated!(
                self,
                self.inputs(&carrier),
                || (vector(self.seed), vector(self.seed_b().unwrap())),
                |_| (),
                |(x, y), _| x.simd_dot(y),
                |dot, ()| vec![dot],
                residue,
            );
        }
        self.guard_runtime(&carrier, fill, residue)
    }

    fn compare_gf256(&self) -> ExitCode {
        let n = self.order;
        let mut state = self.seed;
        let bytes: Vec<_> = (0..n * n).map(|_| splitmix64(&mut state) as u8).collect();
        let field = Gf2mField::gf256();
        let construct = matches!(self.operation, Operation::Construct);
        macro_rules! arm {
            ($label:literal, $element:expr, $residue:expr) => {
                || {
                    let build = || {
                        FieldMatrix::from_row_major(
                            n,
                            n,
                            bytes.iter().copied().map($element).collect(),
                        )
                    };
                    if construct {
                        // The timer covers the drop of what the call built.
                        return self.measure(
                            $label,
                            || {
                                drop(black_box(build()));
                                Some(())
                            },
                            drop,
                        );
                    }
                    Cell {
                        timed_drops: true,
                        ..*self
                    }
                    .field($label, build(), |_, _| unreachable!(), $residue)
                }
            };
        }
        let arms: [&dyn Fn() -> ExitCode; 3] = [
            &arm!("Gf2mField", |byte| field.element(u64::from(byte)), |v| v
                .value()),
            &arm!("Gf256<Poly11d>", Gf256::<Poly11d>::new, |v| u64::from(
                v.value()
            )),
            &arm!(
                "Gf2mWide",
                |byte| Gf2mWide::<1, Poly11d>::from_u64(u64::from(byte)),
                |v| v.words()[0]
            ),
        ];
        let rotation = std::env::var("GF2_DENSE_ARM_ROTATION")
            .ok()
            .and_then(|r| r.parse::<usize>().ok())
            .unwrap_or(0);
        for i in 0..arms.len() {
            let status = arms[(i + rotation) % arms.len()]();
            if status != ExitCode::SUCCESS {
                return status;
            }
        }
        ExitCode::SUCCESS
    }

    fn binary(&self) -> ExitCode {
        if self.guard.is_some() {
            return self.guard_binary();
        }
        let matrix = splitmix_bits(self.order, self.order, self.seed);
        let dump_bits = |a: &BitMatrix| {
            dump(
                (0..self.order)
                    .flat_map(|row| (0..self.order).map(move |col| u64::from(a.get(row, col)))),
            );
        };
        if self.smoke {
            dump_bits(&matrix);
        }
        match self.operation {
            Operation::Pluq => {
                let source = self.smoke.then(|| matrix.clone());
                self.measure(
                    "GF(2)",
                    || Some(matrix.ple()),
                    |factors| {
                        let rank = factors.rank();
                        let (permutation, lower, echelon) = factors.into_factors();
                        let product = &lower * &echelon;
                        let source = source.expect("smoke input");
                        for (row, &permuted) in permutation.indices().iter().enumerate() {
                            assert_eq!(
                                product.row_words(permuted),
                                source.row_words(row),
                                "wrong PLE factorization"
                            );
                        }
                        dump([rank as u64]);
                    },
                )
            }
            Operation::Rref => self.measure(
                "GF(2)",
                || Some(matrix.rref_with_metadata()),
                |out| {
                    dump_bits(&out.matrix);
                },
            ),
            Operation::Invert => self.measure("GF(2)", || matrix.inv(), |inv| dump_bits(&inv)),
            Operation::Solve => {
                use gf2_core::BitVec;

                let mut state = self.seed ^ RHS_SALT;
                let mut rhs = BitVec::with_capacity(self.order);
                for _ in 0..self.order {
                    rhs.push_bit(splitmix64(&mut state) & 1 != 0);
                }
                let dump_vector = |v: &BitVec| dump((0..v.len()).map(|i| u64::from(v.get(i))));
                if self.smoke {
                    dump_vector(&rhs);
                }
                self.measure("GF(2)", || matrix.solve(&rhs), |v| dump_vector(&v))
            }
            _ => usage(),
        }
    }
}

struct BinaryModulus<const DEGREE: usize, const LOW: u64>;
impl<const DEGREE: usize, const LOW: u64> Gf2mWideConfig<1> for BinaryModulus<DEGREE, LOW> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 1] = [LOW];
    const NAME: &'static str = "BinaryModulus";
}

struct Quadratic7;
impl ConstQuotientConfig<2> for Quadratic7 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

struct Quadratic31;
impl ConstQuotientConfig<2> for Quadratic31 {
    type BaseField = Fp<31>;
    const MODULUS: [Fp<31>; 2] = [Fp::new(3), Fp::new(29)];
}

// The two tower presentations of @/issue/1ef14481.
struct Cubic31;
impl ExtConfig for Cubic31 {
    type BaseField = Fp<31>;
    const NON_RESIDUE: Fp<31> = Fp::new(3);
}

struct QuadraticOverCubic31;
impl ExtConfig for QuadraticOverCubic31 {
    type BaseField = CubicExt<Cubic31>;
    const NON_RESIDUE: Self::BaseField = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));

    fn quadratic_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        let z = QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one());
        ConstQuotient::<6, Flat31>::for_tower(shape, z)
    }
}

struct Flat31;
impl ConstQuotientConfig<6> for Flat31 {
    type BaseField = Fp<31>;
    const MODULUS: [Fp<31>; 6] = {
        let mut coefficients = [Fp::new(0); 6];
        coefficients[0] = Fp::new(28);
        coefficients
    };
}

struct Base5;
impl ExtConfig for Base5 {
    type BaseField = Fp<5>;
    const NON_RESIDUE: Fp<5> = Fp::new(2);
}

type Y = QuadraticExt<Base5>;
struct Outer5;
impl ConstQuotientConfig<2> for Outer5 {
    type BaseField = Y;
    const MODULUS: [Y; 2] = [
        Y::new(Fp::new(4), Fp::new(4)),
        Y::new(Fp::new(1), Fp::new(0)),
    ];

    fn quotient_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<ConstQuotient<2, Self>, impl FiniteField>> {
        ConstQuotient::<4, Flat5>::for_tower(shape, ConstQuotient::indeterminate())
    }
}

struct Flat5;
impl ConstQuotientConfig<4> for Flat5 {
    type BaseField = Fp<5>;
    const MODULUS: [Fp<5>; 4] = [Fp::new(4), Fp::new(3), Fp::new(4), Fp::new(2)];
}

fn usage() -> ExitCode {
    eprintln!("usage: fieldmatrix_dense --dense-cell|--dense-smoke OP FIELD_ID N --seed UINT64");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    d37::run_witness(run)
}

fn run(args: Vec<String>) -> ExitCode {
    if args.is_empty() || args == ["--test"] || args == ["--bench"] {
        return ExitCode::SUCCESS;
    }
    if args == ["--d37", "list"] {
        return list_guard_cells();
    }
    let (guard, args) = match args.as_slice() {
        [prefix, count, rest @ ..] if prefix == "--d37" => {
            let Some(request) = d37::Request::parse(count) else {
                return usage();
            };
            (Some(request), rest)
        }
        args => (None, args),
    };
    let [mode, token, field, order, flag, seed] = args else {
        return usage();
    };
    if !matches!(mode.as_str(), "--dense-cell" | "--dense-smoke") || flag != "--seed" {
        return usage();
    }
    let carrier = field.split_once('-');
    let modulus = carrier.map_or(field.as_str(), |(_, modulus)| modulus);
    let (modulus, handles) = match modulus.rsplit_once('-') {
        Some((modulus, "pair")) => (modulus, Handles::Pair),
        Some((modulus, "mixed")) => (modulus, Handles::Mixed),
        _ => (modulus, Handles::Shared),
    };
    let binary = modulus.strip_prefix("0x");
    let smoke = mode == "--dense-smoke";
    let shape: Option<Vec<usize>> = order.split('x').map(|side| side.parse().ok()).collect();
    let (Some(operation), Ok(modulus), Some(shape), Ok(seed)) = (
        Operation::parse(token),
        binary.map_or_else(
            || modulus.parse::<u64>(),
            |hex| u64::from_str_radix(hex, 16),
        ),
        shape,
        seed.parse(),
    ) else {
        return usage();
    };
    let shape = match shape[..] {
        [order] => [order; 3],
        [m, k, n] if operation.takes_shape([m, k, n]) => [m, k, n],
        _ => return usage(),
    };
    if shape.iter().any(|side| !(1..=4096).contains(side)) {
        return usage();
    }
    let accepted = match guard {
        Some(_) => !smoke && operation.guard_accepts(field),
        None if carrier.is_some() => false,
        None => !operation.guard_only() || (smoke && operation.is_triangular_inverse()),
    };
    let divides = operation != Operation::MinpolyLow || shape[0] % LOW_DEGREE_BLOCKS == 0;
    if !accepted || !divides {
        return usage();
    }
    let cell = Cell {
        operation,
        token,
        order: shape[0],
        shape,
        seed,
        smoke,
        timed_drops: false,
        swap_heavy: std::env::var("GF2_DENSE_SWAP_HEAVY").as_deref() == Ok("1"),
        guard,
    };
    if let (Some((carrier, _)), None) = (carrier, binary) {
        return match (carrier, modulus) {
            ("quotient", 49) => cell.quadratic::<7, Quadratic7>(),
            ("quotient", 961) => cell.quadratic::<31, Quadratic31>(),
            ("runtime", 49) => cell.runtime_quadratic::<7>(),
            ("runtime", 961) => cell.runtime_quadratic::<31>(),
            ("tower", 31) => cell.winograd::<QuadraticExt<QuadraticOverCubic31>>(
                "QuadraticExt<CubicExt<Fp<31>>>",
                64,
            ),
            ("tower", 5) => cell
                .winograd::<ConstQuotient<2, Outer5>>("ConstQuotient<2,QuadraticExt<Fp<5>>>", 256),
            _ => usage(),
        };
    }
    macro_rules! comparison_primes {
        ($(($p:literal, $rust:literal, $label:literal, $salt:literal, $scope:literal)),* $(,)?) => {{
            $(if modulus == $p { return cell.prime::<$p>($label); })*
        }};
    }
    if binary.is_none() {
        include!("../../../benchmarks/reference/comparison-primes.inc");
        if guard.is_some() && modulus != 2 {
            return usage();
        }
    }
    if let Some((carrier, _)) = carrier {
        return match (carrier, modulus) {
            ("runtime", _) => cell.runtime_extension(modulus, handles),
            (_, 0x25) => cell.byte_extension::<BinaryModulus<5, 0x5>>("GF(2^5)"),
            _ => cell.byte_extension::<Poly11d>("GF(2^8)"),
        };
    }
    match modulus {
        2 => cell.binary(),
        0x13 => cell.byte_extension::<BinaryModulus<4, 0x3>>("GF(2^4)"),
        0x11d
            if !cell.smoke
                && matches!(
                    operation,
                    Operation::Pluq | Operation::Rref | Operation::Invert | Operation::Construct
                )
                && std::env::var("GF2_DENSE_COMPARE_GF256").as_deref() == Ok("1") =>
        {
            cell.compare_gf256()
        }
        0x11d => cell.extension::<Poly11d>("GF(2^8)"),
        0x1002d => cell.extension::<DvbT2Degree16>("GF(2^16)"),
        0x100008299 => cell.extension::<BinaryModulus<32, 0x8299>>("GF(2^32)"),
        _ => usage(),
    }
}
