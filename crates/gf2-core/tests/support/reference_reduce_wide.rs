/// Naive shift-and-XOR polynomial reduction for multi-word operands: the
/// reference oracle for `BarrettReducerWide`.
///
/// `product` has `deg < 2m`; `modulus` holds the low m bits of the polynomial
/// (leading bit at `m` implicit); `1 <= m <= 64 * N`.
pub(crate) fn reference_reduce_wide<const N: usize, const M: usize>(
    product: &[u64; M],
    modulus: &[u64; N],
    m: u32,
) -> [u64; N] {
    const { assert!(M == 2 * N, "reference_reduce_wide: M must equal 2 * N") }
    let mut r = *product;

    let max_bit = 2 * m as usize;
    for bit in (m as usize..max_bit).rev() {
        let w = bit / 64;
        let b = bit % 64;
        if w >= M {
            continue;
        }
        if (r[w] >> b) & 1 == 1 {
            let shift = bit - m as usize;
            let wshift = shift / 64;
            let bshift = (shift % 64) as u32;
            #[allow(clippy::needless_range_loop)]
            for j in 0..N {
                let dst = j + wshift;
                if dst >= M {
                    break;
                }
                r[dst] ^= modulus[j] << bshift;
                if bshift != 0 && dst + 1 < M {
                    r[dst + 1] ^= modulus[j] >> (64 - bshift);
                }
            }
            // XOR in implicit high bit at position (m + shift) = bit.
            r[w] ^= 1u64 << b;
        }
    }

    let mut out = [0u64; N];
    out[..N].copy_from_slice(&r[..N]);
    out
}
