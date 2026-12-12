//! Verify the extended ternary Golay weight enumerator and Steiner system.
//!
//! Run with `cargo run --release -p gf2-coding --example ternary_golay_design`.

use std::collections::BTreeSet;

use gf2_coding::weight::{macwilliams_over, weight_distribution_over};
use gf2_core::field::{
    matrix::{gemm, FieldMatrix},
    FieldIdentity, FiniteField,
};
use gf2_core::gfp::Fp;

type F3 = Fp<3>;

pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {
    // README snippet start
    let g = golay_generator();
    assert_eq!(g.rank(), 6);
    assert_eq!(gemm(&g, &g.transpose()), FieldMatrix::<F3>::zeros(6, 6));
    let counts = weight_distribution_over(&g)?;
    assert_eq!(counts, [1, 0, 0, 0, 0, 0, 264, 0, 0, 440, 0, 0, 24]);
    assert_eq!(macwilliams_over(&F3::new(0).field_id(), &counts)?, counts);
    let blocks = minimum_supports(&g);
    assert_eq!(blocks.len(), 132);
    assert!(five_subset_multiplicities(&blocks).all(|count| count == 1));

    // README snippet end
    println!("Verified the extended ternary Golay weight enumerator and S(5, 6, 12).");
    Ok(())
}

fn golay_generator() -> FieldMatrix<F3> {
    // Parity block of the systematic generator from SageMath 10.10
    // (`@/citation/SageMath2026`), codes.GolayCode(GF(3), extended=True).generator_matrix().
    let parity = [
        [2, 0, 1, 2, 1, 2],
        [1, 2, 2, 2, 1, 0],
        [1, 1, 1, 0, 1, 1],
        [1, 1, 0, 2, 2, 2],
        [2, 1, 2, 2, 0, 1],
        [0, 2, 1, 2, 2, 1],
    ];
    let rows = parity.into_iter().enumerate().map(|(i, row)| {
        (0..6)
            .map(move |j| u64::from(i == j))
            .chain(row)
            .map(F3::new)
            .collect()
    });
    FieldMatrix::from_rows(rows.collect())
}

fn minimum_supports(g: &FieldMatrix<F3>) -> BTreeSet<u16> {
    // A coordinate set is encoded by a bit mask, with bit i for coordinate i.
    let transpose = g.transpose();
    (0..3u64.pow(g.rows() as u32))
        .filter_map(|mut index| {
            let coefficients = (0..g.rows())
                .map(|_| {
                    let coefficient = F3::new(index % 3);
                    index /= 3;
                    coefficient
                })
                .collect();
            let word = transpose.matvec(&coefficients);
            let support = word.iter().enumerate().fold(0u16, |mask, (i, symbol)| {
                mask | (u16::from(!symbol.is_zero()) << i)
            });
            (support.count_ones() == 6).then_some(support)
        })
        .collect()
}

fn five_subset_multiplicities(blocks: &BTreeSet<u16>) -> impl Iterator<Item = usize> {
    let mut incidences = [0; 1 << 12];
    for &block in blocks {
        // Removing one point from this six-subset gives each contained five-subset.
        for point in (0..12).filter(|&i| block & (1 << i) != 0) {
            incidences[usize::from(block ^ (1 << point))] += 1;
        }
    }
    incidences
        .into_iter()
        .enumerate()
        .filter(|(subset, _)| subset.count_ones() == 5)
        .map(|(_, count)| count)
}
