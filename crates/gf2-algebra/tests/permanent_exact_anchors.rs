//! Exact campaign anchors for permanent-zero fractions and determinant
//! singularity. The enumeration side retains integer counts. Floating point is
//! used only when the production Clopper-Pearson interval API receives the
//! already exact probability at its comparison boundary.

use gf2_algebra::permanent::{
    determinant_singular_probability, enumerate_permanent_zero_probability, permanent_ryser,
    try_visit_permanent_anchor_matrices, ExactProbability,
};
use gf2_algebra::test_support::random_matrix_with_rng;
use gf2_core::gfp::Fp;
use gf2_core::rng::Lcg;
use gf2_stats::intervals::clopper_pearson_interval;

const VALIDATION_SEED: u64 = 0x4453_4B2F_0000_0001;
const VALIDATION_DRAWS_PER_CELL: u64 = 4_096;
const VALIDATION_INTERVAL_LEVEL: f64 = 0.999;

const ANCHOR_CELLS: &[(u64, usize)] = &[
    (3, 1),
    (3, 2),
    (3, 3),
    (3, 4),
    (5, 1),
    (5, 2),
    (5, 3),
    (7, 1),
    (7, 2),
    (7, 3),
];

fn expected_permanent_anchor(field_order: u64, dimension: usize) -> ExactProbability {
    match (field_order, dimension) {
        (3, 1) => ExactProbability::from_counts(1, 3),
        (3, 2) => ExactProbability::from_counts(33, 81),
        (3, 3) => ExactProbability::from_counts(8_163, 19_683),
        (3, 4) => ExactProbability::from_counts(17_116_353, 43_046_721),
        (5, 1) => ExactProbability::from_counts(1, 5),
        (5, 2) => ExactProbability::from_counts(145, 625),
        (5, 3) => ExactProbability::from_counts(439_525, 1_953_125),
        (7, 1) => ExactProbability::from_counts(1, 7),
        (7, 2) => ExactProbability::from_counts(385, 2_401),
        (7, 3) => ExactProbability::from_counts(6_188_455, 40_353_607),
        _ => panic!("unsupported permanent anchor q={field_order}, n={dimension}"),
    }
}

fn historical_order_three_reading(field_order: u64) -> ExactProbability {
    // The order-three counts the historical exact-enumeration anchor recorded.
    match field_order {
        3 => ExactProbability::from_counts(8_163, 19_683),
        5 => ExactProbability::from_counts(439_525, 1_953_125),
        7 => ExactProbability::from_counts(6_188_455, 40_353_607),
        _ => panic!("historical order-three readings cover q=3,5,7 only"),
    }
}

fn assert_permanent_anchor(field_order: u64, dimension: usize) {
    let observed = enumerate_permanent_zero_probability(field_order, dimension);
    assert_eq!(
        observed,
        expected_permanent_anchor(field_order, dimension),
        "exhaustive permanent anchor disagreed at q={field_order}, n={dimension}"
    );
    if dimension == 3 {
        assert_eq!(
            observed,
            historical_order_three_reading(field_order),
            "exhaustive order-three count disagreed with the preserved historical reading at q={field_order}"
        );
    }
}

#[test]
fn permanent_anchor_fast_q3_up_to_order_three() {
    for dimension in 1..=3 {
        assert_permanent_anchor(3, dimension);
    }
}

#[test]
fn permanent_anchor_fast_q5_up_to_order_three() {
    for dimension in 1..=3 {
        assert_permanent_anchor(5, dimension);
    }
}

#[test]
fn permanent_anchor_fast_q7_up_to_order_two() {
    for dimension in 1..=2 {
        assert_permanent_anchor(7, dimension);
    }
}

/// The complete enumerations hold `3^16` and `7^9` matrices.
/// `compressed_matrices_q3_n4_k3` and `compressed_matrices_q7_n3_k3` in
/// `compressed_rank.rs` establish their counts, and the unit test in `exact.rs`
/// the permanents they visit.
#[test]
fn permanent_anchor_domain_holds_the_largest_orders() {
    assert_eq!(
        try_visit_permanent_anchor_matrices::<3, _, _>(4, |entries, _| Err(entries.len())),
        Err(16)
    );
    assert_eq!(
        try_visit_permanent_anchor_matrices::<7, _, _>(3, |entries, _| Err(entries.len())),
        Err(9)
    );
}

fn determinant_is_singular(entries: &[u64], field_order: u64, dimension: usize) -> bool {
    let mut reduced = [0_u64; 9];
    reduced[..entries.len()].copy_from_slice(entries);
    for column in 0..dimension {
        let Some(pivot) = (column..dimension).find(|&row| reduced[row * dimension + column] != 0)
        else {
            return true;
        };
        if pivot != column {
            for index in 0..dimension {
                reduced.swap(column * dimension + index, pivot * dimension + index);
            }
        }
        let inverse = modular_power(
            reduced[column * dimension + column],
            field_order - 2,
            field_order,
        );
        for row in (column + 1)..dimension {
            let factor = reduced[row * dimension + column] * inverse % field_order;
            for index in column..dimension {
                let pivot_entry = reduced[column * dimension + index];
                let offset = row * dimension + index;
                reduced[offset] = (reduced[offset] + field_order
                    - factor * pivot_entry % field_order)
                    % field_order;
            }
        }
    }
    false
}

fn modular_power(mut base: u64, mut exponent: u64, modulus: u64) -> u64 {
    let mut result = 1_u64;
    while exponent != 0 {
        if exponent & 1 != 0 {
            result = result * base % modulus;
        }
        base = base * base % modulus;
        exponent >>= 1;
    }
    result
}

fn enumerate_determinant_singular_probability(
    field_order: u64,
    dimension: usize,
) -> ExactProbability {
    let matrix_count = field_order.pow((dimension * dimension) as u32);
    let mut entries = [0_u64; 9];
    let mut singular_count = 0_u64;
    for encoded in 0..matrix_count {
        let mut remaining = encoded;
        for entry in &mut entries[..(dimension * dimension)] {
            *entry = remaining % field_order;
            remaining /= field_order;
        }
        singular_count += u64::from(determinant_is_singular(
            &entries[..(dimension * dimension)],
            field_order,
            dimension,
        ));
    }
    ExactProbability::from_counts(singular_count, matrix_count)
}

#[test]
fn determinant_enumeration_matches_the_finite_n_formula() {
    for &(field_order, dimension) in &[(3, 1), (3, 2), (3, 3), (5, 2), (5, 3), (7, 2)] {
        assert_eq!(
            enumerate_determinant_singular_probability(field_order, dimension),
            determinant_singular_probability(field_order, dimension),
            "determinant formula disagreed at q={field_order}, n={dimension}"
        );
    }
}

fn sampled_zero_count<const Q: u64>(dimension: usize) -> u64 {
    let mut rng = Lcg::new(VALIDATION_SEED);
    let mut zero_count = 0_u64;
    for _ in 0..VALIDATION_DRAWS_PER_CELL {
        let matrix = random_matrix_with_rng::<Q>(&mut rng, dimension);
        zero_count += u64::from(permanent_ryser(&matrix, dimension) == Fp::<Q>::new(0));
    }
    zero_count
}

#[test]
fn seeded_draws_and_clopper_pearson_cover_every_exact_anchor() {
    for &(order, dimension) in ANCHOR_CELLS {
        let zero_count = match order {
            3 => sampled_zero_count::<3>(dimension),
            5 => sampled_zero_count::<5>(dimension),
            7 => sampled_zero_count::<7>(dimension),
            _ => unreachable!("anchor cells use only the supported prime fields"),
        };
        let exact = expected_permanent_anchor(order, dimension);
        let (lower, upper) = clopper_pearson_interval(
            zero_count,
            VALIDATION_DRAWS_PER_CELL,
            VALIDATION_INTERVAL_LEVEL,
        );
        let exact_as_f64 = exact
            .zero_count()
            .to_string()
            .parse::<f64>()
            .expect("small anchor count fits f64")
            / exact
                .matrix_count()
                .to_string()
                .parse::<f64>()
                .expect("small anchor total fits f64");
        assert!(
            lower <= exact_as_f64 && exact_as_f64 <= upper,
            "validation interval {lower:?}..={upper:?} excluded exact {}/{} at q={order}, n={dimension}; \
             seed={VALIDATION_SEED:#x}, draws={VALIDATION_DRAWS_PER_CELL}, level={VALIDATION_INTERVAL_LEVEL}",
            exact.zero_count(),
            exact.matrix_count(),
        );
    }
}
