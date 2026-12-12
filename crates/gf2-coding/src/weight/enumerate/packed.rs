//! Each bit plane holds one bit of a prime coordinate at every position.
//! Distances between two words need only XOR, OR and a single population count.

use gf2_core::field::{FieldId, FieldIdentity};

const LANES: usize = u64::BITS as usize;
pub(super) const DEFAULT_LOOKUP_WORDS: usize = LANES;

pub(super) fn count<F: FieldIdentity>(
    increments: &[Vec<F>],
    field: &FieldId,
    q: usize,
    counts: &mut [u128],
    lookup_words: usize,
) {
    let p = field.characteristic();
    let degree = field.degree();
    let bits = (p - 1).ilog2() as usize + 1;
    let mut coords = Vec::with_capacity(degree);
    // The full label of each symbol fits in at most six bits for q <= 64.
    let rows: Vec<_> = increments
        .iter()
        .map(|row| {
            let mut planes = [0u64; 6];
            for (i, x) in row.iter().enumerate() {
                x.write_prime_coords(&mut coords);
                for (coord, planes) in coords.iter().zip(planes.chunks_exact_mut(bits)) {
                    for (j, plane) in planes.iter_mut().enumerate() {
                        *plane |= ((coord >> j) & 1) << i;
                    }
                }
            }
            planes
        })
        .collect();
    // Every low row multiplies the number of lookup words per plane by q.
    // Balance the halves subject to that budget.
    let low_rows = (rows.len() / degree / 2).min(lookup_words.ilog(q) as usize);
    let hist = match bits * degree {
        2 => walk::<2>(&rows, p, q, degree, low_rows),
        3 => walk::<3>(&rows, p, q, degree, low_rows),
        4 => walk::<4>(&rows, p, q, degree, low_rows),
        5 => walk::<5>(&rows, p, q, degree, low_rows),
        6 => walk::<6>(&rows, p, q, degree, low_rows),
        _ => unreachable!("prime coordinate label width for 2 < q <= 64"),
    };
    for (count, representatives) in counts.iter_mut().zip(hist) {
        *count += u128::from(representatives) * (q as u128 - 1);
    }
}

fn walk<const B: usize>(
    rows: &[[u64; 6]],
    p: u64,
    q: usize,
    degree: usize,
    low_rows: usize,
) -> [u64; LANES + 1] {
    let rows: Vec<[u64; B]> = rows
        .iter()
        .map(|row| std::array::from_fn(|i| row[i]))
        .collect();
    let mut bins = [0u64; LANES + 1];
    let (low, high) = rows.split_at(low_rows * degree);
    let mut table = [[0u64; B]; LANES];
    let mut len = 1;
    for (i, row) in low.iter().enumerate() {
        for j in len..len * p as usize {
            table[j] = table[j - len];
            add(&mut table[j], row, p, degree);
        }
        // Low-only representatives have their last nonzero coefficient
        // equal to the first prime-coordinate unit.
        if i.is_multiple_of(degree) {
            for word in &table[len..2 * len] {
                bins[distance(word, &[0; B])] += 1;
            }
        }
        len *= p as usize;
    }
    // With a normalized high part, subtracting every low word spans the
    // same coset as adding them, and weight becomes Hamming distance.
    super::projective(
        high,
        degree,
        p,
        q as u128,
        |word, delta| add(word, delta, p, degree),
        |word| {
            for offset in &table[..len] {
                bins[distance(word, offset)] += 1;
            }
        },
    );
    bins
}

fn distance<const B: usize>(a: &[u64; B], b: &[u64; B]) -> usize {
    let mut mask = 0;
    for i in 0..B {
        mask |= a[i] ^ b[i];
    }
    mask.count_ones() as usize
}

// For each prime coordinate form the sum and the sum minus p. Select
// the reduced value on carry or when the subtraction did not borrow.
fn add<const B: usize>(x: &mut [u64; B], y: &[u64; B], p: u64, degree: usize) {
    if p == 2 {
        for i in 0..B {
            x[i] ^= y[i];
        }
        return;
    }
    let bits = B / degree;
    for (x, y) in x.chunks_exact_mut(bits).zip(y.chunks_exact(bits)) {
        let mut reduced = [0; B];
        let (mut carry, mut borrow) = (0, 0);
        for i in 0..bits {
            let xor = x[i] ^ y[i];
            let sum = xor ^ carry;
            carry = (x[i] & y[i]) | (xor & carry);
            x[i] = sum;
            if p >> i & 1 == 0 {
                reduced[i] = sum ^ borrow;
                borrow &= !sum;
            } else {
                reduced[i] = !(sum ^ borrow);
                borrow |= !sum;
            }
        }
        let take = carry | !borrow;
        for i in 0..bits {
            x[i] ^= take & (x[i] ^ reduced[i]);
        }
    }
}
