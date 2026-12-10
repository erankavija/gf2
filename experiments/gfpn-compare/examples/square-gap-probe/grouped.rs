use super::{FieldMatrix, F};
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Row<const W: usize>([u64; W]);
#[inline(always)]
fn xtime(v: u64) -> u64 {
    let c = (v >> 3) & 0x1111111111111111;
    ((v & 0x7777777777777777) << 1) ^ c ^ (c << 1)
}
#[target_feature(enable = "avx2")]
unsafe fn product<const W: usize, const D: usize, const G: usize>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    // Subset sums of G consecutive rows of B. Four indices select the contributions
    // of the four polynomial-basis bits; multiplication by x is deferred to output.
    let n = a.rows();
    let groups = n.div_ceil(G);
    let slabs = groups.div_ceil(D);
    let mut idx = vec![[[0u8; 4]; D]; n * slabs];
    for s in 0..slabs {
        for r in 0..n {
            let row = F::as_byte_slice(a.row(r));
            for z in 0..D {
                let k = (s * D + z) * G;
                if k >= n {
                    break;
                }
                let mut oct = [0u8; 8];
                let count = G.min(n - k);
                oct[..count].copy_from_slice(&row[k..k + count]);
                let v = u64::from_le_bytes(oct);
                idx[s * n + r][z] = std::array::from_fn(|p| {
                    (((v >> p) & 0x0101010101010101).wrapping_mul(0x0102040810204080) >> 56) as u8
                });
            }
        }
    }
    let mut out = FieldMatrix::zeros(n, n);
    let mut table = vec![Row([0; W]); (1 << G) * D];
    let mut sums = vec![[Row([0; W]); 4]; n];
    for col in (0..n).step_by(W * 16) {
        sums.fill([Row([0; W]); 4]);
        for s in 0..slabs {
            for z in 0..D {
                let t = &mut table[z << G..(z + 1) << G];
                for h in 0..G {
                    let p = (s * D + z) * G + h;
                    if p >= n {
                        break;
                    }
                    let bytes = F::as_byte_slice(&b.row(p)[col..col + 16 * W]);
                    let base: [u64; W] = std::array::from_fn(|w| {
                        let v = &bytes[16 * w..16 * w + 16];
                        u64::from_le_bytes(v[..8].try_into().unwrap())
                            | (u64::from_le_bytes(v[8..].try_into().unwrap()) << 4)
                    });
                    let (lo, hi) = t.split_at_mut(1 << h);
                    for (l, dest) in lo.iter().zip(hi.iter_mut()) {
                        for w in 0..W {
                            dest.0[w] = l.0[w] ^ base[w];
                        }
                    }
                }
            }
            for (row, indices) in sums.iter_mut().zip(&idx[s * n..]) {
                let mut acc = *row;
                for z in 0..D {
                    let t = &table[(z << G)..((z + 1) << G)];
                    for bit in 0..4 {
                        let selected = t[indices[z][bit] as usize & ((1 << G) - 1)];
                        for w in 0..W {
                            acc[bit].0[w] ^= selected.0[w];
                        }
                    }
                }
                *row = acc;
            }
        }
        for (r, row) in sums.iter().enumerate() {
            let dest = F::as_byte_slice_mut_unchecked(out.row_mut(r));
            for (w, bytes) in dest[col..col + 16 * W].chunks_exact_mut(16).enumerate() {
                let v = row[0].0[w] ^ xtime(row[1].0[w] ^ xtime(row[2].0[w] ^ xtime(row[3].0[w])));
                bytes[..8].copy_from_slice(&(v & 0x0f0f0f0f0f0f0f0f).to_le_bytes());
                bytes[8..].copy_from_slice(&((v >> 4) & 0x0f0f0f0f0f0f0f0f).to_le_bytes());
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
        ($w:literal,$d:literal,$g:literal) => {{
            assert_eq!(unsafe { product::<$w, $d, $g>(&a, &b) }, want);
            super::measured(
                || unsafe { product::<$w, $d, $g>(black_box(&a), black_box(&b)) },
                9,
                if n == 256 { 6 } else { 1 },
            )
        }};
    }
    match which {
        "w4d4g8" => time!(4, 4, 8),
        "w4d8g8" => time!(4, 8, 8),
        "w8d4g8" => time!(8, 4, 8),
        "w8d8g8" => time!(8, 8, 8),
        "w4d8g6" => time!(4, 8, 6),
        "w8d4g6" => time!(8, 4, 6),
        "w8d8g6" => time!(8, 8, 6),
        "w8d8g7" => time!(8, 8, 7),
        "w8d8g4" => time!(8, 8, 4),
        "w8d16g5" => time!(8, 16, 5),
        "w4d4g5" => time!(4, 4, 5),
        "w16d4g7" => time!(16, 4, 7),
        "w16d4g6" => time!(16, 4, 6),
        _ => unreachable!(),
    }
}
