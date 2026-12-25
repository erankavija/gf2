//! MacWilliams duality of weight distributions.

use std::collections::HashSet;

use gf2_coding::weight::{macwilliams, macwilliams_over, weight_distribution_over};
use gf2_core::field::{matrix::FieldMatrix, FieldIdentity, FieldPoly};
use gf2_core::gf2m::Gf2mField;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::QuotientField;
use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};

#[path = "../examples/ternary_golay_design.rs"]
mod ternary_golay_design;

#[test]
fn readme_golay_design_matches_compiled_example() -> Result<(), Box<dyn std::error::Error>> {
    let readme = include_str!("../../../README.md");
    let source = include_str!("../examples/ternary_golay_design.rs");
    let snippet = readme
        .split_once("<!-- Ternary Golay design -->\n\n```rust\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    let compiled = source
        .split_once("    // README snippet start\n")
        .unwrap()
        .1
        .split_once("\n    // README snippet end")
        .unwrap()
        .0;
    let compiled = compiled
        .lines()
        .map(|line| line.strip_prefix("    ").unwrap());
    assert!(snippet.lines().count() <= 10);
    assert_eq!(snippet, compiled.collect::<Vec<_>>().join("\n"));
    ternary_golay_design::main()
}

fn tuples<F: Clone>(alphabet: &[F], length: usize) -> impl Iterator<Item = Vec<F>> + '_ {
    let q = alphabet.len();
    (0..q.pow(length as u32)).map(move |mut index| {
        (0..length)
            .map(|_| {
                let digit = index % q;
                index /= q;
                alphabet[digit].clone()
            })
            .collect()
    })
}

fn check_weight_duality<F: FieldIdentity>(g: &FieldMatrix<F>, rank: usize, alphabet: &[F]) {
    let n = g.cols();
    let q = alphabet.len() as u128;
    let zero = alphabet[0].zero_like();
    let field = zero.field_id();
    assert_eq!(field.order(), Some(q));

    // Recompute each row combination before deduplicating, without row reduction.
    let words: HashSet<Vec<F>> = tuples(alphabet, g.rows())
        .map(|coefficients| {
            let mut word = vec![zero.clone(); n];
            for (row, coefficient) in coefficients.iter().enumerate() {
                for (symbol, entry) in word.iter_mut().zip(g.row(row).iter()) {
                    *symbol += coefficient.clone() * entry;
                }
            }
            word
        })
        .collect();
    let mut primal = vec![0u128; n + 1];
    for word in words {
        primal[word.iter().filter(|x| !x.is_zero()).count()] += 1;
    }

    // Visit the ambient space and filter by the original parity equations Gx = 0.
    let mut dual = vec![0u128; n + 1];
    for word in tuples(alphabet, n) {
        let orthogonal = (0..g.rows()).all(|row| {
            g.row(row)
                .iter()
                .zip(&word)
                .fold(zero.clone(), |sum, (entry, symbol)| {
                    sum + entry.clone() * symbol
                })
                .is_zero()
        });
        if orthogonal {
            dual[word.iter().filter(|x| !x.is_zero()).count()] += 1;
        }
    }

    let case = format!("q = {q}, rank = {rank}, G = {g:?}");
    assert_eq!((primal[0], dual[0]), (1, 1), "{case}");
    assert_eq!(primal.iter().sum::<u128>(), q.pow(rank as u32), "{case}");
    assert_eq!(
        dual.iter().sum::<u128>(),
        q.pow((n - rank) as u32),
        "{case}"
    );
    assert_eq!(weight_distribution_over(g).unwrap(), primal, "{case}");
    assert_eq!(macwilliams_over(&field, &primal).unwrap(), dual, "{case}");
    assert_eq!(macwilliams_over(&field, &dual).unwrap(), primal, "{case}");
    if q == 2 {
        assert_eq!(macwilliams(&primal).unwrap(), dual, "{case}");
        assert_eq!(macwilliams(&dual).unwrap(), primal, "{case}");
    }
}

fn seeded_cases<F: FieldIdentity>(alphabet: &[F]) {
    let zero = alphabet[0].zero_like();
    let one = zero.one_like();
    for (rows, cols) in [(0, 0), (2, 0), (0, 4), (2, 4)] {
        check_weight_duality(&FieldMatrix::new(rows, cols, zero.clone()), 0, alphabet);
    }
    for n in [1, 3] {
        let mut full = FieldMatrix::new(n, n, zero.clone());
        for i in 0..n {
            full.set(i, i, one.clone());
        }
        check_weight_duality(&full, n, alphabet);
    }

    for (seed, n) in [(17, 3), (43, 4), (101, 5)] {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut columns: Vec<_> = (0..n).collect();
        columns.shuffle(&mut rng);
        let mut g = FieldMatrix::new(4, n, zero.clone());
        for (row, &pivot) in columns[..2].iter().enumerate() {
            g.set(row, pivot, one.clone());
            for &col in &columns[2..] {
                g.set(row, col, alphabet.choose(&mut rng).unwrap().clone());
            }
        }
        // A nontrivial dependent row and a zero row leave the rank at two.
        for col in 0..n {
            g.set(2, col, g.get(0, col) + &g.get(1, col));
        }
        check_weight_duality(&g, 2, alphabet);
    }
}

#[test]
fn weight_duality_matches_exhaustive_enumeration_over_prime_fields() {
    seeded_cases(&[0, 1].map(Fp::<2>::new));
    seeded_cases(&[0, 1, 2].map(Fp::<3>::new));
    seeded_cases(&[0, 1, 2, 3, 4].map(Fp::<5>::new));
}

#[test]
fn weight_duality_matches_exhaustive_enumeration_over_extension_fields() {
    let gf4 = Gf2mField::new(2, 0b111);
    seeded_cases(&[0, 1, 2, 3].map(|x| gf4.element(x)));

    type F3 = Fp<3>;
    let modulus = FieldPoly::new([1, 0, 1].map(F3::new).into());
    let gf9 = QuotientField::new(F3::new(0), modulus).unwrap();
    let alphabet: Vec<_> = (0..9)
        .map(|i| gf9.element(vec![F3::new(i % 3), F3::new(i / 3)]).unwrap())
        .collect();
    seeded_cases(&alphabet);
}
