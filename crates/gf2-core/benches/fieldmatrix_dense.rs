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

#[path = "common/d37.rs"]
mod d37;

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use gf2_core::bench_seed::{
    fp_matrix_from_seed, fp_vec_from_seed, gf2m_wide_1_matrix_from_seed, gf2m_wide_1_vec_from_seed,
    splitmix64,
};
use gf2_core::field::expr::Evaluate;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::triangular::{trmm_upper, trsm_upper, trtri_lower, trtri_upper, trtrm};
use gf2_core::field::{FieldPoly, FieldVec, FiniteField};
use gf2_core::gf2m::{Gf256, Gf2mByte, Gf2mField, Gf2mWide, Gf2mWideConfig, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::matrix::BitMatrix;

const RHS_SALT: u64 = 0xDEADBEEFCAFEBABE;
/// The native drivers draw the second product operand from this seed salt.
const PRODUCT_SALT: u64 = 0x1111_1111_1111_1111;
/// Element operations per call of a vector cell, which repeats its operation
/// to keep the timer cost negligible.
const VECTOR_WORK: usize = 1 << 16;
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
}

impl Operation {
    fn parse(token: &str) -> Option<Self> {
        match token {
            "pluq" => Some(Self::Pluq),
            "ref" => Some(Self::Ref),
            "rref" => Some(Self::Rref),
            "rref-with-transform" => Some(Self::RrefWithTransform),
            "invert" => Some(Self::Invert),
            "solve" => Some(Self::Solve),
            "charpoly" => Some(Self::Charpoly),
            "minpoly" => Some(Self::Minpoly),
            "fgemm" => Some(Self::Fgemm),
            "construct" => Some(Self::Construct),
            "trtri-upper" => Some(Self::TrtriUpper),
            "trtri-lower" => Some(Self::TrtriLower),
            "trsm-upper" => Some(Self::TrsmUpper),
            "trmm-upper" => Some(Self::TrmmUpper),
            "trtrm" => Some(Self::Trtrm),
            "dot" => Some(Self::Dot),
            "axpy" => Some(Self::Axpy),
            "inverse" => Some(Self::Inverse),
            "poly-mul" => Some(Self::PolyMul),
            "poly-divrem" => Some(Self::PolyDivrem),
            "mul-add" => Some(Self::MulAdd),
            "add-mul" => Some(Self::AddMul),
            "combine" => Some(Self::Combine),
            _ => None,
        }
    }

    fn is_triangular_inverse(self) -> bool {
        matches!(self, Self::TrtriUpper | Self::TrtriLower)
    }

    /// Whether a cell exists only under `--d37`, apart from the smoke run of
    /// a triangular inverse.
    fn guard_only(self) -> bool {
        !matches!(
            self,
            Self::Pluq
                | Self::Ref
                | Self::Rref
                | Self::RrefWithTransform
                | Self::Invert
                | Self::Solve
                | Self::Charpoly
                | Self::Minpoly
                | Self::Fgemm
                | Self::Construct
        )
    }

    fn guard_accepts(self, field: &str) -> bool {
        match field {
            "runtime-0x11d" => matches!(
                self,
                Self::TrsmUpper
                    | Self::TrmmUpper
                    | Self::Trtrm
                    | Self::Dot
                    | Self::Axpy
                    | Self::PolyMul
                    | Self::PolyDivrem
                    | Self::MulAdd
                    | Self::AddMul
                    | Self::Combine
            ),
            "byte-0x11d" => matches!(
                self,
                Self::Pluq | Self::Rref | Self::Solve | Self::PolyMul | Self::Inverse
            ),
            "0x11d" => matches!(
                self,
                Self::Pluq | Self::Rref | Self::Invert | Self::TrtriUpper | Self::TrtriLower
            ),
            _ if field.parse::<u64>().is_err() => false,
            _ => matches!(
                self,
                Self::Pluq
                    | Self::Rref
                    | Self::Invert
                    | Self::Fgemm
                    | Self::TrtriUpper
                    | Self::TrtriLower
                    | Self::MulAdd
                    | Self::AddMul
                    | Self::Combine
            ),
        }
    }

    /// The salt of the second operand's seed.
    fn second_operand(self) -> Option<u64> {
        match self {
            Self::Solve => Some(RHS_SALT),
            Self::Fgemm
            | Self::TrsmUpper
            | Self::TrmmUpper
            | Self::Trtrm
            | Self::Dot
            | Self::Axpy
            | Self::PolyMul
            | Self::PolyDivrem
            | Self::MulAdd
            | Self::AddMul
            | Self::Combine => Some(PRODUCT_SALT),
            _ => None,
        }
    }
}

struct Cell<'a> {
    operation: Operation,
    token: &'a str,
    order: usize,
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

/// The first entry that is neither zero nor one.
fn scalar<F: FiniteField>(entries: &[F]) -> F {
    let nontrivial = entries.iter().find(|x| !x.is_zero() && !x.is_one());
    nontrivial.expect("a nontrivial entry").clone()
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

    /// `fill` takes the rows, the columns and the seed. In-place operations
    /// consume a clone made before the timer starts.
    fn guard<F: FiniteField>(
        &self,
        request: d37::Request,
        carrier: &str,
        fill: impl Fn(usize, usize, u64) -> FieldMatrix<F>,
    ) -> ExitCode {
        let n = self.order;
        let seed_b = self.operation.second_operand().map(|salt| self.seed ^ salt);
        let inputs = serde_json::json!({
            "selector": self.token, "carrier": carrier, "shape": ([n; 3]),
            "seed_a": self.seed, "seed_b": seed_b,
        });
        let vector = |len, seed| FieldVec::from(fill(1, len, seed).row(0).to_vec());
        match self.operation {
            Operation::Solve => request.run(
                inputs,
                || (fill(n, n, self.seed), vector(n, seed_b.unwrap())),
                |(a, rhs)| d37::timed(|| a.solve(rhs)),
            ),
            Operation::Dot | Operation::Axpy => request.run(
                inputs,
                || (vector(n, self.seed), vector(n, seed_b.unwrap())),
                |(x, y)| {
                    let repeats = VECTOR_WORK / n;
                    if self.operation == Operation::Dot {
                        return d37::timed(|| {
                            for _ in 0..repeats {
                                black_box(black_box(x).dot_product(black_box(y)));
                            }
                            Some(())
                        });
                    }
                    let factor = scalar(x.as_slice());
                    let mut sum = y.clone();
                    d37::timed(|| {
                        for _ in 0..repeats {
                            black_box(&mut sum).axpy(&factor, black_box(x));
                        }
                        Some(sum)
                    })
                },
            ),
            Operation::Inverse => request.run(
                inputs,
                || {
                    let mut entries = fill(1, n, self.seed);
                    zeros_to_one(&mut entries, |_, _| true);
                    entries
                },
                |entries| {
                    d37::timed(|| {
                        for _ in 0..VECTOR_WORK / n {
                            for value in entries.row(0).iter() {
                                black_box(black_box(value).inv());
                            }
                        }
                        Some(())
                    })
                },
            ),
            Operation::PolyMul | Operation::PolyDivrem => request.run(
                inputs,
                || {
                    let poly = |len, seed| {
                        let mut coefficients = fill(1, len, seed);
                        zeros_to_one(&mut coefficients, |_, col| col + 1 == len);
                        FieldPoly::new(coefficients.row(0).to_vec())
                    };
                    let len = match self.operation {
                        Operation::PolyDivrem => 2 * n,
                        _ => n,
                    };
                    (poly(len, self.seed), poly(n, seed_b.unwrap()))
                },
                |(a, b)| match self.operation {
                    Operation::PolyDivrem => d37::timed(|| Some(a.div_rem(b))),
                    _ => d37::timed(|| Some(a * b)),
                },
            ),
            _ => request.run(
                inputs,
                || {
                    let mut a = fill(n, n, self.seed);
                    let mut b = seed_b.map(|seed| fill(n, n, seed));
                    match self.operation {
                        Operation::TrtriUpper | Operation::TrtriLower => {
                            self.triangular_inverse_operand(&mut a);
                        }
                        Operation::TrsmUpper | Operation::TrmmUpper => {
                            zeros_to_one(&mut a, |row, col| row == col);
                        }
                        Operation::Trtrm => {
                            // `trtrm` requires zeros above the diagonal of L.
                            let lower = b.as_mut().unwrap();
                            let zero = lower.get(0, 0).zero_like();
                            for row in 0..n {
                                lower.row_mut(row)[row + 1..].fill(zero.clone());
                            }
                        }
                        _ => {}
                    }
                    (a, b)
                },
                |(a, b)| match self.operation {
                    Operation::Pluq => {
                        let input = a.clone();
                        d37::timed(|| Some(input.ple()))
                    }
                    Operation::Rref => d37::timed(|| Some(a.rref())),
                    Operation::Invert => d37::timed(|| a.inv()),
                    Operation::Fgemm => d37::timed(|| Some(gemm(a, b.as_ref().unwrap()))),
                    Operation::TrtriUpper | Operation::TrtriLower => {
                        d37::timed(self.triangular_inverse(a))
                    }
                    Operation::TrsmUpper | Operation::TrmmUpper | Operation::Trtrm => {
                        let mut out = b.as_ref().unwrap().clone();
                        d37::timed(|| {
                            let (a, view) = (a.submat(.., ..), out.submat_mut(.., ..));
                            match self.operation {
                                Operation::TrsmUpper => trsm_upper(a, view),
                                Operation::TrmmUpper => trmm_upper(a, view),
                                _ => trtrm(view, a),
                            }
                            Some(out)
                        })
                    }
                    Operation::MulAdd | Operation::AddMul => {
                        let b = b.as_ref().unwrap();
                        let mut out = a.clone();
                        d37::timed(|| {
                            match self.operation {
                                Operation::MulAdd => (a * b + a).evaluate_into(&mut out),
                                _ => (a + a * b).evaluate_into(&mut out),
                            }
                            Some(out)
                        })
                    }
                    Operation::Combine => {
                        let b = b.as_ref().unwrap();
                        let (alpha, beta) = (scalar(a.row(0)), scalar(b.row(0)));
                        let mut out = a.clone();
                        d37::timed(|| {
                            (a * alpha + b * beta).evaluate_into(&mut out);
                            Some(out)
                        })
                    }
                    _ => unreachable!(),
                },
            ),
        }
    }

    fn prime<const P: u64>(&self, label: &str) -> ExitCode {
        if let Some(request) = self.guard {
            return self.guard(request, &format!("Fp<{P}>"), fp_matrix_from_seed::<P>);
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

    fn byte_extension<C: Gf2mWideConfig<1>>(&self, label: &str) -> ExitCode {
        let fill = |len, mut seed| {
            (0..len)
                .map(|_| Gf2mByte::<C>::new(splitmix64(&mut seed) as u8))
                .collect()
        };
        let matrix =
            |rows, cols, seed| FieldMatrix::from_row_major(rows, cols, fill(rows * cols, seed));
        if let Some(request) = self.guard {
            return self.guard(request, "Gf2mByte<Poly11d>", matrix);
        }
        let matrix = |seed| matrix(self.order, self.order, seed);
        let residue = |v: Gf2mByte<C>| u64::from(v.value());
        let a = matrix(self.seed);
        if matches!(self.operation, Operation::Fgemm) {
            return self.product(label, a, matrix(self.seed ^ PRODUCT_SALT), residue);
        }
        self.field(label, a, fill, residue)
    }

    fn extension<C: Gf2mWideConfig<1>>(&self, label: &str) -> ExitCode {
        if let Some(request) = self.guard {
            return self.guard(
                request,
                "Gf2mWide<1,Poly11d>",
                gf2m_wide_1_matrix_from_seed::<C>,
            );
        }
        self.field(
            label,
            gf2m_wide_1_matrix_from_seed::<C>(self.order, self.order, self.seed),
            gf2m_wide_1_vec_from_seed::<C>,
            |value| value.words()[0],
        )
    }

    fn runtime_extension(&self, request: d37::Request) -> ExitCode {
        let field = Gf2mField::new(8, 0x11d);
        self.guard(request, "Gf2mField<0x11d>", |rows, cols, mut seed| {
            let entries = (0..rows * cols)
                .map(|_| field.element(u64::from(splitmix64(&mut seed) as u8)))
                .collect();
            FieldMatrix::from_row_major(rows, cols, entries)
        })
    }

    fn compare_gf256(&self) -> ExitCode {
        let n = self.order;
        let mut state = self.seed;
        let bytes: Vec<_> = (0..n * n).map(|_| splitmix64(&mut state) as u8).collect();
        let field = Gf2mField::new(8, 0x11d);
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
        let mut matrix = BitMatrix::zeros(self.order, self.order);
        let mut state = self.seed;
        for row in 0..self.order {
            for col in 0..self.order {
                matrix.set(row, col, splitmix64(&mut state) & 1 != 0);
            }
        }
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

fn usage() -> ExitCode {
    eprintln!("usage: fieldmatrix_dense --dense-cell|--dense-smoke OP FIELD_ID N --seed UINT64");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args == ["--test"] || args == ["--bench"] {
        return ExitCode::SUCCESS;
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
    let binary = modulus.strip_prefix("0x");
    let smoke = mode == "--dense-smoke";
    let (Some(operation), Ok(modulus), Ok(order @ 1..=4096), Ok(seed)) = (
        Operation::parse(token),
        binary.map_or_else(
            || modulus.parse::<u64>(),
            |hex| u64::from_str_radix(hex, 16),
        ),
        order.parse(),
        seed.parse(),
    ) else {
        return usage();
    };
    let accepted = match guard {
        Some(_) => !smoke && operation.guard_accepts(field),
        None => {
            carrier.is_none()
                && (!operation.guard_only() || (smoke && operation.is_triangular_inverse()))
        }
    };
    if !accepted {
        return usage();
    }
    let cell = Cell {
        operation,
        token,
        order,
        seed,
        smoke,
        timed_drops: false,
        swap_heavy: std::env::var("GF2_DENSE_SWAP_HEAVY").as_deref() == Ok("1"),
        guard,
    };
    macro_rules! comparison_primes {
        ($(($p:literal, $rust:literal, $label:literal, $salt:literal, $scope:literal)),* $(,)?) => {{
            $(if modulus == $p { return cell.prime::<$p>($label); })*
        }};
    }
    if binary.is_none() {
        include!("../../../benchmarks/reference/comparison-primes.inc");
        if guard.is_some() {
            return usage();
        }
    }
    if let (Some(request), Some((carrier, _))) = (guard, carrier) {
        return if carrier == "runtime" {
            cell.runtime_extension(request)
        } else {
            cell.byte_extension::<Poly11d>("GF(2^8)")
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
        0x1002d => cell.extension::<BinaryModulus<16, 0x2d>>("GF(2^16)"),
        0x100008299 => cell.extension::<BinaryModulus<32, 0x8299>>("GF(2^32)"),
        _ => usage(),
    }
}
