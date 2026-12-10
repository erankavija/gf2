use super::{mul4, FieldMatrix, F};
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Row<const W: usize>([u64; W]);
#[inline(always)]
fn u_times(v: u64) -> u64 {
    let mask = 0x5555555555555555;
    let c = (v >> 1) & mask;
    ((v & mask) << 1) ^ c ^ (c << 1)
}
#[target_feature(enable = "avx2")]
unsafe fn gf4<const W: usize, const D: usize, const G: usize>(
    a: &[u8],
    b: &[u8],
    n: usize,
) -> Vec<u8> {
    let size = 1 << (2 * G);
    let slabs = n.div_ceil(G * D);
    let mut idx = vec![[0u8; D]; slabs * n];
    for s in 0..slabs {
        for r in 0..n {
            for z in 0..D {
                let start = (s * D + z) * G;
                let mut c = 0;
                for k in 0..G {
                    if start + k < n {
                        c |= a[r * n + start + k] << (k * 2);
                    }
                }
                idx[s * n + r][z] = c;
            }
        }
    }
    let mut t = vec![Row([0; W]); size * D];
    let mut sums = vec![Row([0; W]); n];
    let mut out = vec![0; n * n];
    for col in (0..n).step_by(W * 32) {
        sums.fill(Row([0; W]));
        for s in 0..slabs {
            for z in 0..D {
                let t = &mut t[z * size..(z + 1) * size];
                for digit in 0..G {
                    let p = (s * D + z) * G + digit;
                    if p >= n {
                        break;
                    }
                    let bytes = &b[p * n + col..][..W * 32];
                    let base: [u64; W] = std::array::from_fn(|w| {
                        let v = bytes[32 * w..32 * w + 32].as_chunks::<8>().0;
                        u64::from_le_bytes(v[0])
                            | (u64::from_le_bytes(v[1]) << 2)
                            | (u64::from_le_bytes(v[2]) << 4)
                            | (u64::from_le_bytes(v[3]) << 6)
                    });
                    let u = base.map(u_times);
                    let prefix = 1 << (2 * digit);
                    let (lo, tail) = t.split_at_mut(prefix);
                    let (a1, tail) = tail.split_at_mut(prefix);
                    let (a2, a3) = tail.split_at_mut(prefix);
                    for k in 0..prefix {
                        for w in 0..W {
                            let x = lo[k].0[w];
                            a1[k].0[w] = x ^ base[w];
                            a2[k].0[w] = x ^ u[w];
                            a3[k].0[w] = x ^ (base[w] ^ u[w]);
                        }
                    }
                }
            }
            for (row, indices) in sums.iter_mut().zip(&idx[s * n..]) {
                let mut acc = row.0;
                for z in 0..D {
                    let selected = t[z * size + (usize::from(indices[z]) & (size - 1))];
                    for w in 0..W {
                        acc[w] ^= selected.0[w];
                    }
                }
                row.0 = acc;
            }
        }
        for (r, row) in sums.iter().enumerate() {
            for (w, v) in row.0.iter().enumerate() {
                let dest = &mut out[r * n + col + w * 32..][..32];
                for (bit, bytes) in dest.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    *bytes = ((v >> (bit * 2)) & 0x0303030303030303).to_le_bytes();
                }
            }
        }
    }
    out
}
fn product<const W: usize, const D: usize, const G: usize>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    // u=x²+x generates GF(4), x²=x+u. a=a0+x*a1 in the tower basis.
    let sub = [0, 1, 6, 7];
    let mut decode = [[0; 2]; 16];
    let mut encode = [[0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            let v = sub[i] ^ mul4(2, sub[j]);
            decode[v as usize] = [i as u8, j as u8];
            encode[i][j] = v;
        }
    }
    let n = a.rows();
    let parts = |m: &FieldMatrix<F>| {
        let mut v: [Vec<u8>; 3] = std::array::from_fn(|_| vec![0; n * n]);
        for r in 0..n {
            for (j, x) in F::as_byte_slice(m.row(r)).iter().enumerate() {
                let [l, h] = decode[usize::from(*x)];
                v[0][r * n + j] = l;
                v[1][r * n + j] = h;
                v[2][r * n + j] = l ^ h;
            }
        }
        v
    };
    let aa = parts(a);
    let bb = parts(b);
    let p: [Vec<u8>; 3] = std::array::from_fn(|i| unsafe { gf4::<W, D, G>(&aa[i], &bb[i], n) });
    let mut c = FieldMatrix::zeros(n, n);
    for r in 0..n {
        for (j, x) in F::as_byte_slice_mut_unchecked(c.row_mut(r))
            .iter_mut()
            .enumerate()
        {
            let k = r * n + j;
            let l = p[0][k] ^ ([0, 2, 3, 1][p[1][k] as usize]);
            let h = p[2][k] ^ p[0][k];
            *x = encode[l as usize][h as usize];
        }
    }
    c
}
pub fn run(n: usize, which: &str) {
    let a = super::data::<4, 3>(n, "fgemm_rect");
    let b = super::data::<4, 3>(n, "fgemm_rect_b");
    let want = super::gemm(&a, &b);
    assert!(std::is_x86_feature_detected!("avx2"));
    use std::hint::black_box;
    macro_rules! time {
        ($w:literal,$d:literal,$g:literal) => {{
            assert_eq!(product::<$w, $d, $g>(&a, &b), want);
            super::measured(
                || product::<$w, $d, $g>(black_box(&a), black_box(&b)),
                7,
                if n == 256 { 3 } else { 1 },
            )
        }};
    }
    match which {
        "g2" => time!(8, 8, 2),
        "g3" => time!(8, 8, 3),
        "g4" => time!(8, 4, 4),
        "g3w16" => time!(16, 4, 3),
        "g3w4" => time!(4, 8, 3),
        _ => unreachable!(),
    }
}
