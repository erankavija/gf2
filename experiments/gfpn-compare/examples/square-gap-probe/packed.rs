// Fixed-width register rows and an optional lookup on two quartic coefficients.
use super::{FieldMatrix, F};
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Word<const W: usize>([u64; W]);

fn multiples<const W: usize>(b: &[F]) -> [[u64; W]; 16] {
    let mut t = [[0; W]; 16];
    for (w, bytes) in t[1].iter_mut().zip(F::as_byte_slice(b).chunks_exact(16)) {
        *w = u64::from_le_bytes(bytes[..8].try_into().unwrap())
            | (u64::from_le_bytes(bytes[8..].try_into().unwrap()) << 4);
    }
    for i in [2, 4, 8] {
        for j in 0..W {
            let v = t[i / 2][j];
            let c = (v >> 3) & 0x1111111111111111;
            t[i][j] = ((v & 0x7777777777777777) << 1) ^ c ^ (c << 1);
        }
        for k in 1..i {
            for j in 0..W {
                t[i + k][j] = t[k][j] ^ t[i][j];
            }
        }
    }
    t
}
#[target_feature(enable = "avx2")]
unsafe fn product<const W: usize, const D: usize, const PAIR: bool>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    // Scratch supports only the complete square tiles exercised by its caller.
    let n = a.rows();
    let step = if PAIR { 2 } else { 1 };
    let radix = if PAIR { 256 } else { 16 };
    let mut out = FieldMatrix::zeros(n, n);
    let mut tab = vec![Word([0; W]); radix * D];
    let mut sums = vec![Word([0; W]); n];
    let mut idx = vec![0u8; n * n / step];
    for start in (0..n).step_by(D * step) {
        for r in 0..n {
            let left = F::as_byte_slice(a.row(r));
            for z in 0..D {
                let j = start + z * step;
                idx[start / step * n + r * D + z] = if PAIR {
                    left[j] | (left[j + 1] << 4)
                } else {
                    left[j]
                };
            }
        }
    }
    for col in (0..n).step_by(16 * W) {
        sums.fill(Word([0; W]));
        for start in (0..n).step_by(step * D) {
            for z in 0..D {
                let p = start + z * step;
                let lo = multiples::<W>(&b.row(p)[col..col + 16 * W]);
                if PAIR {
                    let hi = multiples::<W>(&b.row(p + 1)[col..col + 16 * W]);
                    for h in 0..16 {
                        for l in 0..16 {
                            for w in 0..W {
                                tab[z * 256 + h * 16 + l].0[w] = lo[l][w] ^ hi[h][w];
                            }
                        }
                    }
                } else {
                    for l in 0..16 {
                        tab[z * 16 + l] = Word(lo[l]);
                    }
                }
            }
            let left = &idx[start / step * n..][..n * D];
            for (row, indices) in sums.iter_mut().zip(left.as_chunks::<D>().0) {
                let mut acc = row.0;
                for z in 0..D {
                    let t = &tab[z * radix + usize::from(indices[z]) % radix].0;
                    for w in 0..W {
                        acc[w] ^= t[w];
                    }
                }
                row.0 = acc;
            }
        }
        for (r, row) in sums.iter().enumerate() {
            let dest = F::as_byte_slice_mut_unchecked(out.row_mut(r));
            for (bytes, w) in dest[col..col + 16 * W].chunks_exact_mut(16).zip(row.0) {
                bytes[..8].copy_from_slice(&(w & 0x0f0f0f0f0f0f0f0f).to_le_bytes());
                bytes[8..].copy_from_slice(&((w >> 4) & 0x0f0f0f0f0f0f0f0f).to_le_bytes());
            }
        }
    }
    out
}
pub fn run(n: usize, which: &str) {
    let a = super::data::<4, 3>(n, "fgemm_rect");
    let b = super::data::<4, 3>(n, "fgemm_rect_b");
    let want = super::gemm(&a, &b);
    assert!(std::is_x86_feature_detected!("avx2"));
    use std::hint::black_box;
    macro_rules! time {
        ($w:literal,$d:literal,$pair:literal) => {{
            assert_eq!(unsafe { product::<$w, $d, $pair>(&a, &b) }, want);
            super::measured(
                || unsafe { product::<$w, $d, $pair>(black_box(&a), black_box(&b)) },
                9,
                if n == 256 { 6 } else { 1 },
            )
        }};
    }
    match which {
        "r4d1p0" => time!(4, 1, false),
        "r4d1p1" => time!(4, 1, true),
        "r4d2p0" => time!(4, 2, false),
        "r4d2p1" => time!(4, 2, true),
        "r4d4p0" => time!(4, 4, false),
        "r4d4p1" => time!(4, 4, true),
        "r4d8p0" => time!(4, 8, false),
        "r4d8p1" => time!(4, 8, true),
        "r4d16p0" => time!(4, 16, false),
        "r4d16p1" => time!(4, 16, true),
        "r4d32p0" => time!(4, 32, false),
        "r4d32p1" => time!(4, 32, true),
        "r8d1p0" => time!(8, 1, false),
        "r8d1p1" => time!(8, 1, true),
        "r8d2p0" => time!(8, 2, false),
        "r8d2p1" => time!(8, 2, true),
        "r8d4p0" => time!(8, 4, false),
        "r8d4p1" => time!(8, 4, true),
        "r8d8p0" => time!(8, 8, false),
        "r8d8p1" => time!(8, 8, true),
        "r8d16p0" => time!(8, 16, false),
        "r8d16p1" => time!(8, 16, true),
        "r8d32p0" => time!(8, 32, false),
        "r8d32p1" => time!(8, 32, true),
        "r16d1p0" => time!(16, 1, false),
        "r16d1p1" => time!(16, 1, true),
        "r16d2p0" => time!(16, 2, false),
        "r16d2p1" => time!(16, 2, true),
        "r16d4p0" => time!(16, 4, false),
        "r16d4p1" => time!(16, 4, true),
        "r16d8p0" => time!(16, 8, false),
        "r16d8p1" => time!(16, 8, true),
        "r16d16p0" => time!(16, 16, false),
        "r16d16p1" => time!(16, 16, true),
        "r16d32p0" => time!(16, 32, false),
        "r16d32p1" => time!(16, 32, true),
        "r32d1p0" => time!(32, 1, false),
        "r32d1p1" => time!(32, 1, true),
        "r32d2p0" => time!(32, 2, false),
        "r32d2p1" => time!(32, 2, true),
        "r32d4p0" => time!(32, 4, false),
        "r32d4p1" => time!(32, 4, true),
        "r32d8p0" => time!(32, 8, false),
        "r32d8p1" => time!(32, 8, true),
        "r32d16p0" => time!(32, 16, false),
        "r32d16p1" => time!(32, 16, true),
        "r32d32p0" => time!(32, 32, false),
        "r32d32p1" => time!(32, 32, true),
        "w16d8" => time!(16, 8, false),
        "w16d16" => time!(16, 16, false),
        "w32d8" => time!(32, 8, false),
        "w32d16" => time!(32, 16, false),
        "w64d8" => time!(64, 8, false),
        "pair4d8" => time!(4, 8, true),
        "pair8d4" => time!(8, 4, true),
        "pair8d8" => time!(8, 8, true),
        "pair16d4" => time!(16, 4, true),
        _ => unreachable!(),
    }
}
