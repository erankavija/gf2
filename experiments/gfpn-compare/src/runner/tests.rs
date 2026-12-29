use super::*;
use crate::fixture::{generate, operand_seed};
use crate::grid::{certify, Field, Regime};
use crate::protocol::{read_data, write_data, Payload, Storage};
use gf2_core::field::sparse_matrix::SpFieldMatrix;
use gf2_core::field::FieldPoly;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::ConstQuotientConfig;

struct Certification;
impl FieldTask for Certification {
    type Output = (u64, Vec<u64>);
    fn run<F: ConstField + FieldIdentity>(self) -> Result<Self::Output> {
        let mut coords = Vec::new();
        F::one().write_prime_coords(&mut coords);
        Ok((F::zero().field_id().characteristic(), coords))
    }
}

#[test]
fn all_frozen_fields_certify() {
    for &field in Field::ALL {
        let (p, coords) = dispatch(field, Certification).unwrap();
        assert_eq!(p, field.spec().p);
        assert_eq!(coords.len(), field.spec().degree);
        assert_eq!(coords[0], 1);
        assert!(coords[1..].iter().all(|&c| c == 0));
    }
}

#[test]
fn reducible_modulus_is_rejected_by_dispatch_certification() {
    struct Reducible;
    impl ConstQuotientConfig<2> for Reducible {
        type BaseField = Fp<7>;
        const MODULUS: [Fp<7>; 2] = [Fp::new(6), Fp::new(0)];
    }
    let error = certify::<2, Reducible>().unwrap_err();
    assert!(error.to_string().contains("reducible"), "{error}");
}

fn small_cells(field: Field) -> Vec<Cell> {
    Grid::for_field(field)
        .cells()
        .into_iter()
        .filter(|c| c.field == field)
        .map(|mut c| {
            c.rows = 16;
            c.cols = if c.cols == 512 { 32 } else { 16 };
            c.regime = match c.regime {
                Regime::Rank(_) => Regime::Rank(8),
                Regime::RowWeight(w) => Regime::RowWeight(w.min(4)),
                r => r,
            };
            c
        })
        .collect()
}

struct RegimeChecks(Field);
impl FieldTask for RegimeChecks {
    type Output = ();
    fn run<F: ConstField + FieldIdentity>(self) -> Result<()> {
        for cell in small_cells(self.0) {
            let inputs = generate::<F>(cell)?;
            match cell.regime {
                Regime::Rank(r) => assert_eq!(inputs[0].dense().rank(), r),
                Regime::FullRank => {
                    let a = inputs[0].dense();
                    assert_eq!(a.rank(), cell.rows.min(cell.cols));
                    if cell.rows == cell.cols {
                        assert_eq!(gemm(a, &a.inv().unwrap()), FieldMatrix::identity(cell.rows));
                    }
                }
                Regime::Degree8 => {
                    let a = inputs[0].dense();
                    let p = a.minpoly();
                    assert_eq!(p.degree(), Some(8));
                    let expected = FieldPoly::new(vec![
                        F::one(),
                        F::one(),
                        F::zero(),
                        F::zero(),
                        F::zero(),
                        F::zero(),
                        F::zero(),
                        F::zero(),
                        F::one(),
                    ]);
                    assert_eq!(p, expected);
                }
                Regime::RowWeight(w) => {
                    let a = inputs[0].sparse();
                    assert_eq!(a.nnz(), cell.rows * w);
                    for row in 0..cell.rows {
                        let entries: Vec<_> = a.row_iter(row).collect();
                        assert_eq!(entries.len(), w);
                        assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
                        assert!(entries.iter().all(|(_, v)| !v.is_zero()));
                    }
                }
                Regime::DenseRandom => {}
            }
        }
        Ok(())
    }
}

#[test]
fn quadratic_rank_inverse_and_degree8_regimes() {
    dispatch(Field::F7D2, RegimeChecks(Field::F7D2)).unwrap();
}

#[test]
fn degree5_rank_inverse_and_degree8_regimes() {
    dispatch(Field::F3D5, RegimeChecks(Field::F3D5)).unwrap();
}

fn product<F: ConstField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    let mut c = FieldMatrix::zeros(a.rows(), b.cols());
    for i in 0..a.rows() {
        for j in 0..b.cols() {
            let mut value = F::zero();
            for k in 0..a.cols() {
                value += a.get(i, k) * b.get(k, j);
            }
            c.set(i, j, value);
        }
    }
    c
}

fn canonical_rref<F: ConstField>(r: &FieldMatrix<F>) {
    let mut previous = None;
    let mut zero_row = false;
    for i in 0..r.rows() {
        let pivot = (0..r.cols()).find(|&j| !r.get(i, j).is_zero());
        if let Some(pivot) = pivot {
            assert!(!zero_row);
            assert!(previous.is_none_or(|p| p < pivot));
            assert!(r.get(i, pivot).is_one());
            for row in 0..r.rows() {
                if row != i {
                    assert!(r.get(row, pivot).is_zero());
                }
            }
            previous = Some(pivot);
        } else {
            zero_row = true;
        }
    }
}

struct OutputChecks(Field);
impl FieldTask for OutputChecks {
    type Output = ();
    fn run<F: ConstField + FieldIdentity>(self) -> Result<()> {
        for cell in small_cells(self.0) {
            let root = tempfile::tempdir()?;
            let fixture = root.path().join("fixture");
            let out = root.path().join("out");
            crate::write_fixture(cell, &fixture)?;
            let inputs = load(cell, &fixture, CoordinateOrder::Power, &F::zero())?;
            let timing = run_cell(cell, &fixture, &out, Some(1), Duration::ZERO)?;
            assert_eq!(timing.cell, cell.id());
            assert_eq!(timing.calls, 1);
            assert_eq!(timing.ns_per_call, timing.total_ns as f64);
            assert_eq!(timing.workers, 1);
            if cell.field.spec().name == "7^8"
                && matches!(
                    cell.operation,
                    Operation::SparseMatvec | Operation::SparseMatmat
                )
            {
                let report = serde_json::to_value(&timing)?;
                assert_eq!(report["routes"]["sparse_product"], "packed-convolution");
                assert_eq!(
                    report["routes"]["packing_bytes"],
                    inputs[0].sparse().nnz() * 16
                );
                assert_eq!(report["cold_ns"], timing.total_ns as u64);
            }
            if cell.field == Field::P62D4
                && matches!(
                    cell.operation,
                    Operation::SparseMatvec | Operation::SparseMatmat
                )
            {
                let report = serde_json::to_value(&timing)?;
                assert_eq!(report["routes"]["sparse_product"], "native");
                assert_eq!(report["routes"]["packing_bytes"], 0);
            }
            if Grid::for_field(cell.field) == Grid::OffGrid {
                let spec = cell.field.spec();
                if spec.p == 2 {
                    assert!(timing.routes.is_none());
                } else {
                    let routes = timing.routes.unwrap();
                    let exceeds_packed_order = spec
                        .p
                        .checked_pow(spec.degree as u32)
                        .is_none_or(|order| order > 1 << 16);
                    assert_eq!(
                        routes.packed_power_table,
                        exceeds_packed_order.then_some(false)
                    );
                    assert_eq!(routes.panel.is_some(), cell.operation == Operation::Gemm);
                }
            }
            assert!(!out.join("output.json").exists());
            let op = cell.operation;
            if op == Operation::Ple {
                let rank = fs::read_to_string(out.join("rank.txt"))?
                    .trim()
                    .parse::<usize>()?;
                assert_eq!(
                    fs::read_to_string(out.join("rank.txt"))?,
                    format!("{rank}\n")
                );
                let p_bytes = fs::read(out.join("P.bin"))?;
                let indices = p_bytes
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|&s| u64::from_le_bytes(s) as usize)
                    .collect();
                let p = Permutation::from_indices(indices);
                let l = Payload::dense("L", cell.rows, rank).read::<F>(&out, false)?;
                let e = Payload::dense("E", rank, cell.cols).read::<F>(&out, false)?;
                assert_eq!(l.dense().shape(), (cell.rows, rank));
                assert_eq!(e.dense().shape(), (rank, cell.cols));
                assert_eq!(p.apply(&product(l.dense(), e.dense())), *inputs[0].dense());
                for i in 0..rank {
                    assert!(l.dense().get(i, i).is_one());
                }
                for i in 0..cell.rows {
                    for j in i + 1..rank {
                        assert!(l.dense().get(i, j).is_zero());
                    }
                }
                let pivots: Vec<_> = (0..rank)
                    .map(|i| {
                        (0..cell.cols)
                            .find(|&j| !e.dense().get(i, j).is_zero())
                            .unwrap()
                    })
                    .collect();
                assert!(pivots.windows(2).all(|p| p[0] < p[1]));
                continue;
            }
            let vector = matches!(
                op,
                Operation::Solve
                    | Operation::SparseMatvec
                    | Operation::Charpoly
                    | Operation::Minpoly
            );
            let result = Payload::for_cell(cell, &out)?.read::<F>(&out, vector)?;
            use Operation::*;
            match op {
                Gemm => assert_eq!(
                    *result.dense(),
                    product(inputs[0].dense(), inputs[1].dense())
                ),
                Inv => assert_eq!(
                    product(inputs[0].dense(), result.dense()),
                    FieldMatrix::identity(cell.rows)
                ),
                Solve => assert_eq!(
                    inputs[0].dense().matvec(result.vector()),
                    *inputs[1].vector()
                ),
                Rref | SparseRref => {
                    let a = if op == Rref {
                        inputs[0].dense().clone()
                    } else {
                        inputs[0].sparse().to_dense()
                    };
                    let r = if op == Rref {
                        result.dense().clone()
                    } else {
                        result.sparse().to_dense()
                    };
                    canonical_rref(&r);
                    let mut stacked = FieldMatrix::zeros(2 * cell.rows, cell.cols);
                    for i in 0..cell.rows {
                        for j in 0..cell.cols {
                            stacked.set(i, j, a.get(i, j));
                            stacked.set(i + cell.rows, j, r.get(i, j));
                        }
                    }
                    assert_eq!(a.rank(), r.rank());
                    assert_eq!(stacked.rank(), a.rank());
                    if op == Rref {
                        let rank = fs::read_to_string(out.join("rank.txt"))?
                            .trim()
                            .parse::<usize>()?;
                        assert_eq!(rank, r.rank());
                        let transform_out = root.path().join("transform");
                        let timing = run_cell_variant(
                            cell,
                            &fixture,
                            &transform_out,
                            Some(1),
                            Duration::ZERO,
                            Carrier::Quotient,
                            RrefMode::WithTransform,
                        )?;
                        assert_eq!(timing.calls, 1);
                        assert_eq!(
                            fs::read(out.join("R.bin"))?,
                            fs::read(transform_out.join("R.bin"))?
                        );
                    }
                }
                Charpoly | Minpoly => {
                    let coefficients = result.vector();
                    assert!(coefficients.get(coefficients.len() - 1).is_one());
                    let polynomial = FieldPoly::new(coefficients.iter().copied().collect());
                    let a = inputs[0].dense();
                    assert_eq!(
                        polynomial.eval_at_matrix(a),
                        FieldMatrix::zeros(cell.rows, cell.cols)
                    );
                    if op == Charpoly {
                        assert_eq!(polynomial.degree(), Some(cell.rows));
                    }
                    if cell.regime == Regime::Degree8 {
                        assert_eq!(polynomial.degree(), Some(8));
                    }
                }
                SparseMatvec => assert_eq!(
                    *result.vector(),
                    inputs[0].sparse().to_dense().matvec(inputs[1].vector())
                ),
                SparseMatmat => assert_eq!(
                    *result.dense(),
                    product(&inputs[0].sparse().to_dense(), inputs[1].dense())
                ),
                SparseMatmul => assert_eq!(
                    result.sparse().to_dense(),
                    product(
                        &inputs[0].sparse().to_dense(),
                        &inputs[1].sparse().to_dense()
                    )
                ),
                Ple => unreachable!(),
            }
        }
        Ok(())
    }
}

#[test]
fn quadratic_all_output_contracts_round_trip() {
    dispatch(Field::F7D2, OutputChecks(Field::F7D2)).unwrap();
}

#[test]
fn degree5_all_output_contracts_round_trip() {
    dispatch(Field::F3D5, OutputChecks(Field::F3D5)).unwrap();
}

#[test]
fn off_grid_output_contracts_round_trip() {
    for &field in Field::OFF_GRID {
        dispatch(field, OutputChecks(field)).unwrap();
    }
}

#[test]
fn fixture_reproducibility_digests_and_repetition() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cell = Cell {
        field: Field::F7D2,
        operation: Operation::Gemm,
        rows: 4,
        cols: 4,
        regime: Regime::DenseRandom,
    };
    let first = root.path().join("first");
    let second = root.path().join("second");
    let out = root.path().join("out");
    let one = crate::write_fixture(cell, &first)?;
    let two = crate::write_fixture(cell, &second)?;
    assert_eq!(
        fs::read(first.join("fixture.json"))?,
        fs::read(second.join("fixture.json"))?
    );
    for (i, (a, b)) in one.operands.iter().zip(two.operands).enumerate() {
        assert_eq!(a.seed, Some(operand_seed(cell, i)));
        assert_eq!(a.storage, Storage::Dense);
        assert_eq!(a.files[0].sha256, b.files[0].sha256);
        assert_eq!(
            fs::read(first.join(&a.files[0].name))?,
            fs::read(second.join(&b.files[0].name))?
        );
        assert_eq!(
            fs::metadata(first.join(&a.files[0].name))?.len(),
            (cell.rows * cell.cols * 2 * 8) as u64
        );
    }
    if gf2_core::bench_seed::bench_enabled() {
        let timing = run_cell(cell, &first, &out, Some(1), Duration::from_millis(2))?;
        assert!(timing.calls >= 1);
        assert!(timing.total_ns >= 2_000_000);
    }
    let pooled = run_cell(cell, &second, &out, Some(2), Duration::ZERO)?;
    assert_eq!(
        (pooled.workers, pooled.calling_thread),
        (2, CallingThread::PoolWorker)
    );
    let direct = run_cell(cell, &second, &out, None, Duration::ZERO)?;
    assert_eq!(direct.calling_thread, CallingThread::Main);
    fs::write(first.join("A.bin"), [0; 256])?;
    assert!(run_cell(cell, &first, &out, Some(1), Duration::ZERO)
        .unwrap_err()
        .to_string()
        .contains("SHA-256 mismatch"));
    assert!(run_cell(cell, &second, &out, Some(0), Duration::ZERO).is_err());
    Ok(())
}

#[test]
fn a_sample_separates_the_first_call_of_forward_sparse_only() -> Result<()> {
    let ns = Duration::from_nanos;
    for (split_first, minimum, calls, total) in [
        (true, 0, 1, 17),
        (true, 10, 2, 10),
        (false, 0, 1, 17),
        (false, 10, 1, 17),
        (false, 20, 2, 21),
    ] {
        let mut elapsed = [17, 4, 6].into_iter();
        let (sample, _) = sample(
            split_first,
            ns(minimum),
            || Ok(((), ns(elapsed.next().unwrap()))),
            Ok,
        )?;
        let cold = split_first.then_some(ns(17));
        let expected = Sample {
            calls,
            total: ns(total),
            cold,
        };
        assert_eq!(sample, expected);
    }
    Ok(())
}

#[test]
fn a_warmed_sample_times_at_least_one_call_and_returns_the_last_output() -> Result<()> {
    let ns = Duration::from_nanos;
    // (durations of the calls, calls in the mean, their total) under a floor of 10.
    for (durations, calls, total) in [
        (&[100, 4, 4, 4][..], 3, 12),
        (&[100, 50][..], 1, 50),
        (&[1, 10][..], 1, 10),
    ] {
        let mut made = 0;
        let mut first = None;
        let (sample, last) = sample(
            true,
            ns(10),
            || {
                made += 1;
                Ok((made, ns(durations[made - 1])))
            },
            |output| {
                first = Some(output);
                Ok(())
            },
        )?;
        assert_eq!(made, durations.len());
        assert_eq!((first, last), (Some(1), Some(durations.len())));
        let expected = Sample {
            calls,
            total: ns(total),
            cold: Some(ns(durations[0])),
        };
        assert_eq!(sample, expected);
    }
    Ok(())
}

#[test]
fn forward_sample_constructs_between_start_and_product_and_checks_the_first_output() -> Result<()> {
    let events = std::cell::RefCell::new(Vec::new());
    let calls = std::cell::Cell::new(0);
    let (_, matrix, last) = sample_forward(
        Duration::from_nanos(1),
        || {
            let events = &events;
            events.borrow_mut().push("start");
            move || {
                events.borrow_mut().push("stop");
                Duration::from_nanos(1)
            }
        },
        || {
            events.borrow_mut().push("build");
            7
        },
        |matrix| {
            events.borrow_mut().push("product");
            calls.set(calls.get() + 1);
            *matrix + calls.get()
        },
        |output| {
            events.borrow_mut().push("check");
            assert_eq!(output, 8);
            Ok(())
        },
    )?;
    assert_eq!(matrix, 7);
    assert_eq!(last, Some(9));
    assert_eq!(
        events.into_inner(),
        ["start", "build", "product", "stop", "check", "start", "product", "stop"]
    );
    Ok(())
}

#[test]
fn forward_sparse_writes_first_output_with_either_sample_floor() -> Result<()> {
    let root = tempfile::tempdir()?;
    for operation in [Operation::SparseMatvec, Operation::SparseMatmat] {
        let cell = small_cells(Field::F7D2)
            .into_iter()
            .find(|cell| cell.operation == operation)
            .unwrap();
        let fixture = root.path().join(operation.name());
        let once = fixture.join("once");
        let repeated = fixture.join("repeated");
        crate::write_fixture(cell, &fixture)?;
        let first = run_cell(cell, &fixture, &once, Some(1), Duration::ZERO)?;
        let steady = run_cell(cell, &fixture, &repeated, Some(1), Duration::from_nanos(1))?;
        assert_eq!(first.calls, 1);
        assert_eq!(first.cold_ns, Some(first.total_ns));
        assert_eq!(
            serde_json::to_value(&first)?["cold_scope"],
            "compressed-rows"
        );
        assert!(steady.cold_ns.is_some());
        assert!(steady.calls > 0);
        assert_eq!(
            steady.ns_per_call,
            steady.total_ns as f64 / steady.calls as f64
        );
        let payload = Payload::for_cell(cell, &once)?;
        for file in payload.files() {
            assert_eq!(fs::read(once.join(&file))?, fs::read(repeated.join(&file))?);
        }
    }
    Ok(())
}

struct EncodingCheck;
impl FieldTask for EncodingCheck {
    type Output = ();
    fn run<F: ConstField + FieldIdentity>(self) -> Result<()> {
        let root = tempfile::tempdir()?;
        let witness = F::zero();
        let id = witness.field_id();
        let p = id.characteristic();
        let d = id.degree();
        let mut matrix = FieldMatrix::zeros(2, 2);
        let mut expected = Vec::new();
        for i in 0..4 {
            let coords: Vec<_> = (0..d).map(|j| (p - 1 - (i + j) as u64 % p) % p).collect();
            matrix.set(i / 2, i % 2, witness.from_prime_coords(&coords)?);
            for word in coords {
                expected.extend_from_slice(&word.to_le_bytes());
            }
        }
        let record = write_data(root.path(), "A", &Data::Dense(matrix.clone()), None)?;
        assert_eq!(fs::read(root.path().join("A.bin"))?, expected);
        assert_eq!(
            *read_data(
                root.path(),
                &record,
                false,
                CoordinateOrder::Power,
                &witness
            )?
            .dense(),
            matrix
        );
        Ok(())
    }
}

#[test]
fn canonical_coordinate_bytes_for_every_field() {
    for &field in Field::ALL.iter().chain(Field::OFF_GRID) {
        dispatch(field, EncodingCheck).unwrap();
    }
}

#[test]
fn runtime_coordinate_payloads_round_trip_at_word_boundaries() -> Result<()> {
    use gf2_core::field::modulus_select::SelectExtension;
    use gf2_core::field::BinaryPrimeExt;
    use gf2_core::gfp::Fp;

    fn check<F: FieldIdentity>(element: F) -> Result<()> {
        let scratch = tempfile::tempdir()?;
        for n in [0, 1, 63, 64, 65] {
            let dense = FieldMatrix::new(n, n, element.clone());
            let sparse = SpFieldMatrix::from_coo(n, n, (0..n).map(|i| (i, i, element.clone())));
            for data in [Data::Dense(dense.clone()), Data::Sparse(sparse.clone())] {
                let record = write_data(scratch.path(), "A", &data, None)?;
                let result = read_data(
                    scratch.path(),
                    &record,
                    false,
                    CoordinateOrder::Power,
                    &element.zero_like(),
                )?;
                match result {
                    Data::Dense(a) => assert_eq!(a, dense),
                    Data::Sparse(a) => assert_eq!(a, sparse),
                    Data::Vector(_) => unreachable!(),
                }
            }
        }
        Ok(())
    }

    let narrow = BinaryPrimeExt::<u64>::select(Fp::new(0), 16)?;
    check(narrow.field().element(0x8001))?;
    let wide = BinaryPrimeExt::<u128>::select(Fp::new(0), 128)?;
    check(wide.field().element((1 << 127) | (1 << 64) | 1))
}

struct PermutationCheck;
impl FieldTask for PermutationCheck {
    type Output = ();
    fn run<F: ConstField + FieldIdentity>(self) -> Result<()> {
        let root = tempfile::tempdir()?;
        let a = Permutation::from_indices(vec![1, 2, 0]).apply(&FieldMatrix::<F>::identity(3));
        let inputs = vec![Data::Dense(a.clone())];
        let (result, _) = call(Operation::Ple, &inputs, RrefMode::Reduced)?;
        let cell = Cell {
            field: Field::F7D2,
            operation: Operation::Ple,
            rows: 3,
            cols: 3,
            regime: Regime::FullRank,
        };
        write_output(root.path(), result, CoordinateOrder::Power)?;
        let bytes = fs::read(root.path().join("P.bin"))?;
        let indices: Vec<_> = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(|&b| u64::from_le_bytes(b) as usize)
            .collect();
        assert_ne!(indices, vec![0, 1, 2]);
        let p = Permutation::from_indices(indices);
        let rank = fs::read_to_string(root.path().join("rank.txt"))?
            .trim()
            .parse::<usize>()?;
        let l = Payload::dense("L", cell.rows, rank).read::<F>(root.path(), false)?;
        let e = Payload::dense("E", rank, cell.cols).read::<F>(root.path(), false)?;
        assert_eq!(p.apply(&product(l.dense(), e.dense())), a);
        Ok(())
    }
}

#[test]
fn written_ple_permutation_uses_destination_to_source_indices() {
    dispatch(Field::F7D2, PermutationCheck).unwrap();
}
