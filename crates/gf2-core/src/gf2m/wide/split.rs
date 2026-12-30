//! The long carry-less product: Karatsuba down to the widest kernel the
//! canonical dispatch runs.

use crate::field::panel_gemm::{with_thread_buffers, ThreadBuffers};
use std::cell::RefCell;
use std::num::NonZeroUsize;

use super::{record_clmul_wide_lane, ProductWrite, WideProductLane};

/// Bounds of the recursive split in [`clmul_slice_with`]: operands of at most
/// `basecase_words` words multiply as one schoolbook product, through a
/// kernel when one is that wide. A longer operand either halves or splits at
/// the smallest `leaf_words · 2^j` at least half its length, so the two
/// full-width subproducts recurse onto whole leaves, whichever needs fewer
/// basecase word products: a basecase of `m` words costs the square of the
/// narrowest kernel width that holds it, or `m^2` without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClmulSplit {
    basecase_words: NonZeroUsize,
    leaf_words: NonZeroUsize,
    /// Holds products under this split on the portable lane.
    #[cfg(any(test, feature = "test-support"))]
    scalar_only: bool,
}

impl ClmulSplit {
    /// The split with basecase width `basecase_words`, aligned to
    /// `leaf_words`.
    #[must_use]
    pub const fn new(basecase_words: NonZeroUsize, leaf_words: NonZeroUsize) -> Self {
        Self {
            basecase_words,
            leaf_words,
            #[cfg(any(test, feature = "test-support"))]
            scalar_only: false,
        }
    }

    /// The width of the widest kernel the canonical dispatch runs on this
    /// host as the basecase (9 words, else 4, else one word on the portable
    /// lane, where the split reduces to single-word products), aligned to the
    /// widest power-of-two kernel width (8, else 4, else 1).
    ///
    #[must_use]
    pub fn structural() -> Self {
        Self::structural_for(false)
    }

    /// [`ClmulSplit::structural`], or with `scalar_only` the one-word split
    /// of the portable lane held on that lane.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn structural_with_choice(scalar_only: bool) -> Self {
        Self::structural_for(scalar_only)
    }

    /// This split with its products held on the portable lane when
    /// `scalar_only`, or on the kernels the host has.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn with_scalar_choice(self, scalar_only: bool) -> Self {
        Self {
            scalar_only,
            ..self
        }
    }

    /// The structural split of the kernels a call with `scalar_only` runs.
    pub(crate) fn structural_for(scalar_only: bool) -> Self {
        let kernels = Kernels::detect(scalar_only);
        let basecase = match kernels {
            Kernels { k9: Some(_), .. } => 9,
            Kernels { k4: Some(_), .. } => 4,
            _ => 1,
        };
        let leaf = kernels.leaf_words();
        Self {
            #[cfg(any(test, feature = "test-support"))]
            scalar_only,
            ..Self::new(
                NonZeroUsize::new(basecase).expect("a positive width"),
                NonZeroUsize::new(leaf).expect("a positive width"),
            )
        }
    }

    /// Whether products under this split stay on the portable lane.
    const fn scalar_only(self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.scalar_only
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            false
        }
    }

    /// Returns the basecase width in words.
    #[must_use]
    pub const fn basecase_words(self) -> usize {
        self.basecase_words.get()
    }

    /// Returns the width split points align to, in words.
    #[must_use]
    pub const fn leaf_words(self) -> usize {
        self.leaf_words.get()
    }
}

// A structural leaf costs at most 9² including padding. For n ≤ 2^d,
// both halves and both aligned widths h and n-h fit depth d-1 (alignment
// is a power of two). Thus even the aligned sum before min costs at most
// 9² · 3^d. Reserving one width bit also keeps 2*h representable.
const fn sparse_limit(bits: u32) -> usize {
    let depth = (u64::MAX / (9 * 9)).ilog(3);
    1 << if depth < bits { depth } else { bits - 1 }
}

#[inline]
pub(super) fn sparse_units<const PREFLIGHT: bool, const BITS: u32>(
    n: usize,
    scalar_only: bool,
) -> usize {
    match n {
        0 | 1 => n,
        2 => 3,
        _ => {
            let max = usize::MAX >> (usize::BITS - BITS);
            let limit = sparse_limit(BITS);
            if PREFLIGHT && n > limit {
                return max;
            }
            let plan = Plan::new(ClmulSplit::structural_for(scalar_only));
            plan.cost(n.min(limit)).min(max as u64) as usize
        }
    }
}

/// The basecase, alignment and kernels one product splits by.
struct Plan {
    basecase: usize,
    leaf: usize,
    kernels: Kernels,
}

impl Plan {
    fn new(split: ClmulSplit) -> Self {
        Self {
            basecase: split.basecase_words(),
            leaf: split.leaf_words(),
            kernels: Kernels::detect(split.scalar_only()),
        }
    }

    /// Scratch words one `n`-word product written as `write` takes: the
    /// accumulated product beside the split's own.
    fn total_scratch_words(&self, n: usize, write: ProductWrite) -> usize {
        let product_words = if write == ProductWrite::Accumulate {
            2 * n
        } else {
            0
        };
        product_words + self.scratch_words(n)
    }

    /// Writes the product of the `n`-word `a` and `b` to `out` as `write`
    /// says, with `scratch` holding at least
    /// [`Plan::total_scratch_words`] words.
    fn run(&self, a: &[u64], b: &[u64], out: &mut [u64], write: ProductWrite, scratch: &mut [u64]) {
        match write {
            ProductWrite::Overwrite => karatsuba(a, b, out, scratch, self, false),
            ProductWrite::Accumulate => {
                let (product, rest) = scratch.split_at_mut(2 * a.len());
                karatsuba(a, b, product, rest, self, false);
                xor(out, product);
            }
        }
    }

    /// The aligned split point of an `n`-word operand, `n > leaf`: the
    /// smallest `leaf · 2^j` at least half of `n`, which is below `n`.
    fn aligned_point(&self, n: usize) -> usize {
        let mut h = self.leaf;
        while 2 * h < n {
            h *= 2;
        }
        h
    }

    /// Word products of one basecase product of `m` words.
    fn basecase_cost(&self, m: usize) -> u64 {
        let width = self.kernels.width_for(m).unwrap_or(m) as u64;
        width * width
    }

    /// Basecase word products of halving `n` words down to the basecase.
    fn halving_cost(&self, n: usize) -> u64 {
        let (mut m, mut leaves) = (n, 1u64);
        while m > self.basecase {
            m = m.div_ceil(2);
            leaves *= 3;
        }
        leaves * self.basecase_cost(m)
    }

    /// Basecase word products of the cheaper split of `n` words.
    fn cost(&self, n: usize) -> u64 {
        if n <= self.basecase {
            return self.basecase_cost(n);
        }
        let halving = self.halving_cost(n);
        if n <= self.leaf {
            return halving;
        }
        let h = self.aligned_point(n);
        halving.min(2 * self.halving_cost(h) + self.cost(n - h))
    }

    /// The split point of `n > basecase` words, and whether the parts halve
    /// from there on: halving whenever the parts of an aligned split cost
    /// more, the aligned point otherwise.
    fn split(&self, n: usize, halve: bool) -> (usize, bool) {
        let half = n.div_ceil(2);
        if halve || n <= self.leaf {
            return (half, true);
        }
        let h = self.aligned_point(n);
        if h == half || self.halving_cost(n) <= 2 * self.halving_cost(h) + self.cost(n - h) {
            (half, true)
        } else {
            (h, false)
        }
    }

    /// An upper bound on the scratch words [`karatsuba`] uses for `n`-word
    /// operands. A node splitting at `h` takes `4h` words and hands the rest
    /// to its children, which run one at a time. A halving chain from `n`
    /// takes `4 Σ ⌈n / 2^k⌉ < 4(n + log2 n) <= 8n`. An aligned point
    /// `h` is `leaf · 2^j`, whose part halves exactly within `4h`, beside a
    /// remainder within `8(n - h)` by induction, so the node takes at most
    /// `max(8h, 8n - 4h) <= 8n`.
    fn scratch_words(&self, n: usize) -> usize {
        if n <= self.basecase {
            0
        } else {
            8 * n
        }
    }
}

/// XOR-accumulates the carry-less product of two `n`-word operands into the
/// `2n`-word `out`, splitting at [`ClmulSplit::structural`].
///
/// Bit `i` of a slice is bit `i & 63` of word `i >> 6`, as in
/// [`super::clmul_wide_slice`], which routes its long widths here.
///
/// # Panics
///
/// Panics unless `a.len() == b.len()` and `out.len() == 2 * a.len()`.
///
/// # Complexity
///
/// `O(n^log2(3))` basecase products and word XORs, with at most `10n` words
/// of live scratch (`8n` for [`clmul_slice_overwrite`]). See
/// [`crate::field::panel_gemm::release_thread_scratch`] for retention.
pub fn clmul_slice(a: &[u64], b: &[u64], out: &mut [u64]) {
    clmul_slice_with(a, b, out, ClmulSplit::structural());
}

/// [`clmul_slice`] under the caller's `split`.
///
/// # Panics
///
/// As [`clmul_slice`].
pub fn clmul_slice_with(a: &[u64], b: &[u64], out: &mut [u64], split: ClmulSplit) {
    check_lengths(a, b, out);
    clmul_into(a, b, out, split, ProductWrite::Accumulate);
}

/// Replaces the `2n` words of `out` with the carry-less product of two
/// `n`-word operands, as [`clmul_slice`] computes it without reading `out`.
///
/// # Panics
///
/// As [`clmul_slice`].
pub fn clmul_slice_overwrite(a: &[u64], b: &[u64], out: &mut [u64]) {
    clmul_slice_overwrite_with(a, b, out, ClmulSplit::structural());
}

/// [`clmul_slice_overwrite`] under the caller's `split`.
///
/// # Panics
///
/// As [`clmul_slice`].
pub fn clmul_slice_overwrite_with(a: &[u64], b: &[u64], out: &mut [u64], split: ClmulSplit) {
    check_lengths(a, b, out);
    clmul_into(a, b, out, split, ProductWrite::Overwrite);
}

fn check_lengths(a: &[u64], b: &[u64], out: &[u64]) {
    assert_eq!(a.len(), b.len(), "clmul_slice: operand lengths differ");
    assert_eq!(
        out.len(),
        2 * a.len(),
        "clmul_slice: product length must be twice the operand length"
    );
}

/// The split product written to `out` as `write` says; lengths as
/// [`clmul_slice`] checks them.
pub(super) fn clmul_into(
    a: &[u64],
    b: &[u64],
    out: &mut [u64],
    split: ClmulSplit,
    write: ProductWrite,
) {
    let n = a.len();
    if n == 0 {
        return;
    }
    let plan = Plan::new(split);
    let need = plan.total_scratch_words(n, write);
    if need == 0 {
        return plan.run(a, b, out, write, &mut []);
    }
    with_thread_buffers(&SCRATCH, |[scratch]| {
        if scratch.len() < need {
            scratch.resize(need, 0);
        }
        plan.run(a, b, out, write, scratch);
    });
}

/// [`clmul_into`] for operands of a width known at compile time, on a stack
/// scratch of at most `10N` words: no heap allocation.
pub(super) fn clmul_array_into<const N: usize>(
    a: &[u64; N],
    b: &[u64; N],
    out: &mut [u64],
    split: ClmulSplit,
    write: ProductWrite,
) {
    if N == 0 {
        return;
    }
    let plan = Plan::new(split);
    let need = plan.total_scratch_words(N, write);
    if need == 0 {
        return plan.run(a, b, out, write, &mut []);
    }
    // `2N` product words for accumulation beside `8N` for the split, as
    // `Plan::scratch_words` bounds it; `[u64; 10 * N]` is not expressible on
    // stable Rust, so ten N-word rows flatten to it.
    let mut scratch = [[0u64; N]; 10];
    let scratch = scratch.as_flattened_mut();
    debug_assert!(need <= scratch.len());
    plan.run(a, b, out, write, scratch);
}

/// The product of two `n`-word operands on the portable lane, split as on a
/// host with no kernel and written to `out` as `write` says.
///
/// # Panics
///
/// As [`clmul_slice`].
pub(crate) fn clmul_portable_into(a: &[u64], b: &[u64], out: &mut [u64], write: ProductWrite) {
    check_lengths(a, b, out);
    if a.is_empty() {
        return;
    }
    let plan = Plan {
        basecase: 1,
        leaf: 1,
        kernels: Kernels::detect(true),
    };
    let mut scratch = vec![0; plan.total_scratch_words(a.len(), write)];
    plan.run(a, b, out, write, &mut scratch);
}

std::thread_local! {
    // Caller-owned split scratch was slower (CORE-09, @/issue/7556f4cf).
    static SCRATCH: RefCell<ThreadBuffers<[Vec<u64>; 1]>> =
        const { RefCell::new(ThreadBuffers::new([Vec::new()])) };
}

#[cfg(not(verify_lean))]
pub(crate) fn release_split_scratch() {
    crate::field::panel_gemm::release_idle(&SCRATCH);
}

/// Allocated bytes in the calling thread's idle split-product buffer.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn split_scratch_bytes() -> usize {
    SCRATCH.with_borrow(ThreadBuffers::bytes)[0]
}

/// Overwrites the `2n` words of `out` with the product of the `n`-word `a`
/// and `b`: with `h` the split point of [`Plan::split`] and
/// `a = a0 + x^(64h) a1`, `b` alike, the
/// product is `P0 + x^(64h) (P0 + P1 + P2) + x^(128h) P2` over `P0 = a0 b0`,
/// `P2 = a1 b1` and `P1 = (a0 + a1)(b0 + b1)`.
fn karatsuba(a: &[u64], b: &[u64], out: &mut [u64], scratch: &mut [u64], plan: &Plan, halve: bool) {
    let n = a.len();
    let (basecase, kernels) = (plan.basecase, &plan.kernels);
    if n <= basecase {
        kernels.product(a, b, out);
        return;
    }
    // Most nodes of a power-of-two product sit right above its 8-word
    // leaves; they run on fixed-size arrays.
    #[cfg(feature = "simd")]
    if let (16, true, Some(fns)) = (n, basecase >= 8, kernels.k8) {
        karatsuba_16(fns, a, b, out);
        return;
    }
    let (h, halve) = plan.split(n, halve);
    let l = n - h;
    let (a0, a1) = a.split_at(h);
    let (b0, b1) = b.split_at(h);
    let (sum_a, rest) = scratch.split_at_mut(h);
    let (sum_b, rest) = rest.split_at_mut(h);
    let (middle, rest) = rest.split_at_mut(2 * h);
    {
        let (low, high) = out.split_at_mut(2 * h);
        karatsuba(a0, b0, low, rest, plan, halve);
        karatsuba(a1, b1, high, rest, plan, halve);
    }
    // The shared run of the two parts vectorizes.
    for (((sa, sb), (x0, y0)), (x1, y1)) in sum_a
        .iter_mut()
        .zip(sum_b.iter_mut())
        .zip(a0.iter().zip(b0))
        .zip(a1.iter().zip(b1))
    {
        *sa = x0 ^ x1;
        *sb = y0 ^ y1;
    }
    sum_a[l..].copy_from_slice(&a0[l..]);
    sum_b[l..].copy_from_slice(&b0[l..]);
    karatsuba(sum_a, sum_b, middle, rest, plan, halve);
    if 2 * l < h {
        // P0 + P1 + P2 has degree below 64(h + l), so it ends inside out.
        xor(middle, &out[..2 * h]);
        xor(&mut middle[..2 * l], &out[2 * h..]);
        let end = out.len();
        xor(&mut out[h..end], &middle[..end - h]);
        return;
    }
    // With out = [L0 L1 H0 H1] in h-word quarters (H1 holds 2l - h words)
    // and middle = [M0 M1], adding P1 + P0 + P2 at word h gives
    // L1 += L0 + H0 + M0 and H0 += L1 + H1 + M1, sharing L1 + H0.
    let (low, high) = out.split_at_mut(2 * h);
    let (l0, l1) = low.split_at_mut(h);
    let (h0, h1) = high.split_at_mut(h);
    let (m0, m1) = middle.split_at(h);
    let top = h1.len();
    for i in 0..h {
        let shared = l1[i] ^ h0[i];
        l1[i] = shared ^ l0[i] ^ m0[i];
        h0[i] = shared ^ m1[i];
    }
    for (word, value) in h0[..top].iter_mut().zip(h1.iter()) {
        *word ^= value;
    }
}

/// [`karatsuba`] of 16-word operands over three exact 8-word kernel calls.
#[cfg(feature = "simd")]
fn karatsuba_16(
    fns: &gf2_kernels_simd::gf2m_wide::ClmulWide512Fns,
    a: &[u64],
    b: &[u64],
    out: &mut [u64],
) {
    let half = |words: &[u64], at: usize| -> [u64; 8] {
        words[at..at + 8].try_into().expect("16-word operands")
    };
    let (a0, a1, b0, b1) = (half(a, 0), half(a, 8), half(b, 0), half(b, 8));
    let (low, high) = out.split_at_mut(16);
    let low: &mut [u64; 16] = low.try_into().expect("a 32-word product");
    let high: &mut [u64; 16] = high.try_into().expect("a 32-word product");
    record_clmul_wide_lane(WideProductLane::Kernel(fns.lane), a0.len());
    (fns.clmul_fn)(&a0, &b0, low);
    (fns.clmul_fn)(&a1, &b1, high);
    let sum_a: [u64; 8] = std::array::from_fn(|i| a0[i] ^ a1[i]);
    let sum_b: [u64; 8] = std::array::from_fn(|i| b0[i] ^ b1[i]);
    let mut middle = [0u64; 16];
    (fns.clmul_fn)(&sum_a, &sum_b, &mut middle);
    for i in 0..8 {
        let shared = low[8 + i] ^ high[i];
        low[8 + i] = shared ^ low[i] ^ middle[i];
        high[i] = shared ^ high[8 + i] ^ middle[8 + i];
    }
}

fn xor(destination: &mut [u64], source: &[u64]) {
    for (word, value) in destination.iter_mut().zip(source) {
        *word ^= value;
    }
}

/// The basecase kernels the canonical dispatch runs on this host.
#[derive(Clone, Copy)]
struct Kernels {
    #[cfg(feature = "simd")]
    k4: Option<&'static gf2_kernels_simd::gf2m_wide::ClmulWide256Fns>,
    #[cfg(feature = "simd")]
    k8: Option<&'static gf2_kernels_simd::gf2m_wide::ClmulWide512Fns>,
    #[cfg(feature = "simd")]
    k9: Option<&'static gf2_kernels_simd::gf2m_wide::ClmulWide571Fns>,
    #[cfg(not(feature = "simd"))]
    k4: Option<()>,
    #[cfg(not(feature = "simd"))]
    k9: Option<()>,
}

impl Kernels {
    /// The width of the narrowest kernel that holds `m` words, if any.
    fn width_for(&self, m: usize) -> Option<usize> {
        #[cfg(feature = "simd")]
        {
            if self.k4.is_some() && m <= 4 {
                return Some(4);
            }
            if self.k8.is_some() && m <= 8 {
                return Some(8);
            }
            if self.k9.is_some() && m <= 9 {
                return Some(9);
            }
        }
        let _ = m;
        None
    }

    /// The widest power-of-two kernel width: 8 words, else 4, else 1.
    fn leaf_words(&self) -> usize {
        #[cfg(feature = "simd")]
        if self.k8.is_some() {
            return 8;
        }
        if self.k4.is_some() {
            4
        } else {
            1
        }
    }

    /// The host's kernels, or none when `scalar_only`.
    fn detect(scalar_only: bool) -> Self {
        #[cfg(not(feature = "simd"))]
        let _ = scalar_only;
        #[cfg(feature = "simd")]
        if !scalar_only {
            return Self {
                k4: crate::simd::maybe_gf2m_wide256(),
                k8: crate::simd::maybe_gf2m_wide().map(|fns| &fns.wide512),
                k9: crate::simd::maybe_gf2m_wide571(),
            };
        }
        Self {
            k4: None,
            #[cfg(feature = "simd")]
            k8: None,
            k9: None,
        }
    }

    /// Overwrites the `2m` words of `out` with the product of the `m`-word
    /// `a` and `b`: zero-padded through the narrowest kernel that holds
    /// them, else the word-by-word schoolbook.
    fn product(&self, a: &[u64], b: &[u64], out: &mut [u64]) {
        #[cfg(feature = "simd")]
        {
            let m = a.len();
            // An exact width runs on the caller's words; a narrower operand
            // is zero-padded to the kernel's width.
            macro_rules! basecase {
                ($fns:expr, $width:literal) => {
                    if let (Some(fns), true) = ($fns, m <= $width) {
                        record_clmul_wide_lane(WideProductLane::Kernel(fns.lane), $width);
                        if let (Ok(x), Ok(y), Ok(z)) =
                            (a.try_into(), b.try_into(), (&mut *out).try_into())
                        {
                            (fns.clmul_fn)(x, y, z);
                        } else {
                            let (mut x, mut y) = ([0u64; $width], [0u64; $width]);
                            let mut z = [0u64; 2 * $width];
                            x[..m].copy_from_slice(a);
                            y[..m].copy_from_slice(b);
                            (fns.clmul_fn)(&x, &y, &mut z);
                            out.copy_from_slice(&z[..2 * m]);
                        }
                        return;
                    }
                };
            }
            basecase!(self.k4, 4);
            basecase!(self.k8, 8);
            basecase!(self.k9, 9);
        }
        record_clmul_wide_lane(WideProductLane::Portable, 1);
        out.fill(0);
        for (i, &x) in a.iter().enumerate() {
            for (j, &y) in b.iter().enumerate() {
                let product = crate::gf2m::barrett::clmul(x, y);
                out[i + j] ^= product as u64;
                out[i + j + 1] ^= (product >> 64) as u64;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_product_charges_selected_leaves() {
        for scalar in [true, false] {
            let plan = Plan::new(ClmulSplit::structural_for(scalar));
            for n in 0..=17 {
                let expected = match n {
                    0 | 1 => n,
                    2 => 3,
                    _ => usize::try_from(plan.cost(n)).unwrap_or(usize::MAX),
                };
                assert_eq!(
                    sparse_units::<false, { usize::BITS }>(n, scalar),
                    expected,
                    "{n} words, scalar={scalar}"
                );
                assert_eq!(sparse_units::<true, { usize::BITS }>(n, scalar), expected);
            }
        }
    }

    #[test]
    fn sparse_product_at_word_count_limit() {
        fn check<const BITS: u32>(scalar: bool) {
            let max = usize::MAX >> (usize::BITS - BITS);
            let limit = sparse_limit(BITS);
            let plan = Plan::new(ClmulSplit::structural_for(scalar));
            if scalar {
                assert_eq!(sparse_units::<false, BITS>(65536, true), 3usize.pow(16));
                if BITS == 32 {
                    assert_eq!(sparse_units::<false, BITS>(1 << 21, true), max);
                }
            }
            if plan.basecase >= 8 && plan.leaf == 8 {
                assert_eq!(sparse_units::<false, BITS>(16, scalar), 3 * 8 * 8);
            }
            for n in [
                65535,
                65536,
                65537,
                1 << 21,
                limit - 1,
                limit,
                limit + 1,
                max,
            ] {
                let cost = plan.cost(n.min(limit));
                let charge = if BITS == 32 {
                    u32::try_from(cost).unwrap_or(u32::MAX) as usize
                } else {
                    usize::try_from(cost).unwrap_or(usize::MAX)
                };
                assert_eq!(sparse_units::<false, BITS>(n, scalar), charge);
                assert_eq!(
                    sparse_units::<true, BITS>(n, scalar),
                    if n > limit { max } else { charge }
                );
            }
        }
        for scalar in [true, false] {
            check::<32>(scalar);
            check::<{ usize::BITS }>(scalar);
        }
    }

    /// Runs every split on exactly [`Plan::scratch_words`] words, so a
    /// recursion that needs more panics on its `split_at_mut`.
    #[test]
    fn karatsuba_fits_the_scratch_bound() {
        let kernels = Kernels::detect(false);
        #[cfg(feature = "simd")]
        gf2_kernels_simd::contract::require_detected("pclmulqdq+sse4.1", kernels.k4);
        let reference = Plan {
            basecase: 1,
            leaf: 1,
            kernels,
        };
        for (basecase, leaf) in [
            (1, 1),
            (1, 8),
            (2, 1),
            (3, 2),
            (4, 4),
            (9, 8),
            (9, 1),
            (5, 64),
        ] {
            let plan = Plan {
                basecase,
                leaf,
                kernels,
            };
            // Each `leaf · 2^j + 1` is an aligned split's widest point.
            let lengths = (1..=160).chain((0..7).map(|j| (leaf << j) + 1));
            for n in lengths {
                let a: Vec<u64> = (0..n as u64)
                    .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
                    .collect();
                let b: Vec<u64> = a.iter().map(|x| x.rotate_left(17) ^ 0xA5A5).collect();
                let mut scratch = vec![0; plan.scratch_words(n)];
                let mut got = vec![0; 2 * n];
                karatsuba(&a, &b, &mut got, &mut scratch, &plan, false);
                let mut want = vec![0; 2 * n];
                let mut wide = vec![0; reference.scratch_words(n)];
                karatsuba(&a, &b, &mut want, &mut wide, &reference, false);
                assert_eq!(got, want, "basecase {basecase}, leaf {leaf}, n {n}");
            }
        }
    }
}
