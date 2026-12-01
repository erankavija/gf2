use std::collections::HashSet;

use gfpn_compare::grid::off_grid_cells;
use gfpn_compare::{cells, find_cell, Budget, Field, Operation, Regime};

#[test]
fn frozen_cell_count_and_filter_independent_ids() {
    let all = cells();
    for _budget in Budget::ALL {
        assert_eq!(all.len(), 154);
        for field in Field::ALL {
            assert_eq!(all.iter().filter(|c| c.field == *field).count(), 22);
        }
    }
    let ids: HashSet<_> = all.iter().map(|c| c.id()).collect();
    assert_eq!(ids.len(), all.len());
    assert!(ids.contains("7^2/gemm/n64"));
    assert!(ids.contains("p62^4/sparse-matvec/n65536-w8"));
    for cell in all
        .into_iter()
        .rev()
        .filter(|c| c.operation == Operation::Gemm)
    {
        assert_eq!(find_cell(&cell.id()), Some(cell));
    }
    assert!(find_cell("7^2/gemm/n63").is_none());
}

#[test]
fn frozen_moduli_and_right_operand_shapes() {
    let expected: &[(&str, u64, &[u64])] = &[
        ("7^2", 7, &[3, 6, 1]),
        ("7^3", 7, &[4, 0, 6, 1]),
        ("31^2", 31, &[3, 29, 1]),
        ("3^5", 3, &[1, 2, 0, 0, 0, 1]),
        ("(2^31-1)^2", 2147483647, &[1, 0, 1]),
        ("p62^2", 4611686018427387847, &[2, 1, 1]),
        ("p62^4", 4611686018427387847, &[2, 1, 0, 0, 1]),
    ];
    assert_eq!(Field::ALL.len(), expected.len());
    for (&field, &(name, p, modulus)) in Field::ALL.iter().zip(expected) {
        let spec = field.spec();
        assert_eq!(spec.name, name);
        assert_eq!(spec.p, p);
        assert_eq!(spec.modulus, modulus);
        assert_eq!(spec.degree + 1, modulus.len());
    }
    for cell in cells() {
        let inputs = cell.inputs();
        if cell.operation == Operation::SparseMatmat {
            assert_eq!((inputs[1].rows, inputs[1].cols), (16384, 16));
        }
    }
}

#[test]
fn off_grid_fields_all_use_the_same_five_distinct_workloads() {
    let frozen_ids: HashSet<_> = cells().into_iter().map(|cell| cell.id()).collect();
    let off_grid = off_grid_cells();
    let ids: HashSet<_> = off_grid.iter().map(|cell| cell.id()).collect();
    assert!(ids.is_disjoint(&frozen_ids));
    assert_eq!(ids.len(), off_grid.len());
    assert_eq!(off_grid.len(), Field::OFF_GRID.len() * 5);
    for &field in Field::OFF_GRID {
        let workloads: Vec<_> = off_grid.iter().filter(|cell| cell.field == field).collect();
        assert_eq!(
            workloads
                .iter()
                .map(|cell| (cell.operation, cell.rows, cell.cols, cell.regime))
                .collect::<Vec<_>>(),
            [
                (Operation::Gemm, 64, 64, Regime::DenseRandom),
                (Operation::Gemm, 256, 256, Regime::DenseRandom),
                (Operation::Gemm, 1024, 1024, Regime::DenseRandom),
                (Operation::Rref, 256, 256, Regime::FullRank),
                (Operation::SparseMatvec, 65536, 65536, Regime::RowWeight(8)),
            ]
        );
        for cell in workloads {
            assert_eq!(find_cell(&cell.id()), Some(*cell));
        }
    }
}
