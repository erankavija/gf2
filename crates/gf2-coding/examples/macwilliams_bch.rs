//! Exercise 2.36 of Guruswami, Rudra and Sudan, *Essential Coding Theory*: the
//! MacWilliams identity. The weight distribution of a binary BCH code follows
//! from the distribution of its dual,
//! $A_w = \frac{1}{|C^\perp|} \sum_u A^\perp_u K_w(u)$ with the Krawtchouk
//! polynomial $K_w(u) = \sum_i (-1)^i \binom{u}{i}\binom{n-u}{w-i}$.
//! BCH(31, 21) is checked against direct enumeration of both codes; for
//! BCH(63, 45), whose $2^{45}$ codewords are out of reach, the identity gives
//! the distribution from the $2^{18}$ dual codewords alone.

use gf2_coding::bch::{BchDecodeOutcome, BinaryBchCode, BinaryBchDecoder, DesignedDistance};
use gf2_coding::traits::block::{BlockEncoder, GeneratorMatrixAccess, ParityCheckMatrixAccess};
use gf2_core::{BitMatrix, BitVec};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Weight distribution of the row space of `basis`, by a Gray-code walk:
/// each step adds one basis row, so every codeword costs one XOR.
fn weight_distribution(basis: &BitMatrix) -> Vec<u128> {
    let rows: Vec<BitVec> = (0..basis.rows()).map(|r| basis.row_as_bitvec(r)).collect();
    let mut counts = vec![0u128; basis.cols() + 1];
    let mut word = BitVec::zeros(basis.cols());
    counts[0] = 1;
    for step in 1u64..1 << rows.len() {
        word.bit_xor_into(&rows[step.trailing_zeros() as usize]);
        counts[word.count_ones()] += 1;
    }
    counts
}

fn binomial(n: i128, k: i128) -> i128 {
    if k < 0 || k > n {
        return 0;
    }
    (0..k).fold(1, |acc, i| acc * (n - i) / (i + 1))
}

/// The primal distribution from the dual's, exactly; `None` if a count is not
/// a non-negative integer, which would falsify the identity.
fn macwilliams(dual: &[u128]) -> Option<Vec<u128>> {
    let n = dual.len() as i128 - 1;
    let size: i128 = dual.iter().sum::<u128>() as i128;
    (0..=n)
        .map(|w| {
            let sum: i128 = (0..=n)
                .map(|u| {
                    let k: i128 = (0..=w)
                        .map(|i| {
                            (if i % 2 == 0 { 1 } else { -1 })
                                * binomial(u, i)
                                * binomial(n - u, w - i)
                        })
                        .sum();
                    dual[u as usize] as i128 * k
                })
                .sum();
            (sum % size == 0 && sum >= 0).then(|| (sum / size) as u128)
        })
        .collect()
}

fn show(name: &str, dist: &[u128]) {
    let terms: Vec<String> = dist
        .iter()
        .enumerate()
        .filter(|(_, &a)| a != 0)
        .map(|(w, a)| format!("A{w}={a}"))
        .collect();
    println!("{name}: {}", terms.join(" "));
}

pub fn main() -> Result<()> {
    for (m, d, enumerate_primal) in [(5, 5usize, true), (6, 7, false)] {
        let code = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            m,
            DesignedDistance::try_from(d as u64)?,
        )?;
        let (n, k) = (code.n(), code.k());
        let dual = weight_distribution(&code.parity_check_matrix()?);
        let primal = macwilliams(&dual).ok_or("MacWilliams transform is not integral")?;
        show(&format!("BCH({n}, {k})^⊥"), &dual);
        show(&format!("BCH({n}, {k}) by MacWilliams"), &primal);
        assert_eq!(primal.iter().sum::<u128>(), 1 << k);
        let d_min = (1..=n).find(|&w| primal[w] != 0).unwrap();
        println!("  minimum distance {d_min} (designed {d})");
        assert!(d_min >= d);

        // Check a received sample against the distribution after correction.
        let codeword = code.encode(&BitVec::random_seeded(k, 1))?;
        let mut received = codeword.clone();
        received.set(0, !received.get(0));
        let outcome = BinaryBchDecoder::new(&code).correct_in_place(&mut received)?;
        assert_eq!(outcome, BchDecodeOutcome::Corrected { count: 1 });
        assert_eq!(received, codeword);
        assert!(primal[received.count_ones()] > 0);

        if enumerate_primal {
            assert_eq!(weight_distribution(&code.generator_matrix()?), primal);
            println!("  matches direct enumeration of all 2^{k} codewords");
        }
    }
    Ok(())
}
