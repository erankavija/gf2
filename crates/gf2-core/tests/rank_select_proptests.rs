//! BitVec storage, mutation, rank and select properties.

use gf2_core::BitVec;
use proptest::prelude::*;

const WORD_BOUNDARIES: [usize; 5] = [0, 1, 63, 64, 65];

fn bitvec_from_bits(bits: &[bool]) -> BitVec {
    let mut bv = BitVec::with_capacity(bits.len());
    for &bit in bits {
        bv.push_bit(bit);
    }
    bv
}

fn check_padding(bv: &BitVec, operation: &str) -> Result<(), TestCaseError> {
    let len = bv.len();
    prop_assert_eq!(
        bv.words().len(),
        len.div_ceil(64),
        "{}: word count at length {}",
        operation,
        len
    );
    let used = len % 64;
    if used != 0 {
        prop_assert_eq!(
            bv.words()[len / 64] >> used,
            0,
            "{}: padding at length {}",
            operation,
            len
        );
    }
    Ok(())
}

proptest! {
    #[test]
    fn rank_counts_ones(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        for i in 0..bv.len() {
            let expected = (0..=i).filter(|&j| bv.get(j)).count();
            prop_assert_eq!(bv.rank(i), expected);
        }
    }

    #[test]
    fn rank_is_monotonic(bytes in prop::collection::vec(any::<u8>(), 1..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        if bv.len() > 1 {
            for i in 0..bv.len() - 1 {
                prop_assert!(bv.rank(i) <= bv.rank(i + 1));
            }
        }
    }

    #[test]
    fn rank_increments_by_at_most_one(bytes in prop::collection::vec(any::<u8>(), 1..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        if bv.len() > 1 {
            for i in 0..bv.len() - 1 {
                let diff = bv.rank(i + 1) - bv.rank(i);
                prop_assert!(diff <= 1);
            }
        }
    }

    #[test]
    fn rank_last_equals_count_ones(bytes in prop::collection::vec(any::<u8>(), 1..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        if !bv.is_empty() {
            prop_assert_eq!(bv.rank(bv.len() - 1), bv.count_ones());
        }
    }

    #[test]
    fn select_returns_set_bits(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        for k in 0..bv.count_ones() {
            if let Some(pos) = bv.select(k) {
                prop_assert!(bv.get(pos), "select({}) = {} but bit is not set", k, pos);
            }
        }
    }

    #[test]
    fn select_out_of_range_is_none(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);
        let total = bv.count_ones();

        prop_assert_eq!(bv.select(total), None);
        prop_assert_eq!(bv.select(total + 1), None);
    }

    #[test]
    fn rank_select_invariant(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        for k in 0..bv.count_ones() {
            if let Some(i) = bv.select(k) {
                prop_assert_eq!(bv.rank(i), k + 1);
            }
        }
    }

    #[test]
    fn select_is_monotonic(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        for k in 0..bv.count_ones().saturating_sub(1) {
            if let (Some(pos_k), Some(pos_k1)) = (bv.select(k), bv.select(k + 1)) {
                prop_assert!(pos_k < pos_k1);
            }
        }
    }

    #[test]
    fn select_covers_all_ones(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        let mut selected_positions = Vec::new();
        for k in 0..bv.count_ones() {
            if let Some(pos) = bv.select(k) {
                selected_positions.push(pos);
            }
        }

        let expected_positions: Vec<usize> = (0..bv.len()).filter(|&i| bv.get(i)).collect();
        prop_assert_eq!(selected_positions, expected_positions);
    }

    #[test]
    fn rank_before_select(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        for k in 0..bv.count_ones() {
            if let Some(i) = bv.select(k) {
                if i > 0 {
                    prop_assert_eq!(bv.rank(i - 1), k);
                }
            }
        }
    }

    #[test]
    fn rank_all_zeros(len in 0usize..1000) {
        let bv = BitVec::zeros(len);

        for i in 0..len {
            prop_assert_eq!(bv.rank(i), 0);
        }
    }

    #[test]
    fn rank_all_ones(len in 1usize..1000) {
        let bv = BitVec::ones(len);

        for i in 0..len {
            prop_assert_eq!(bv.rank(i), i + 1);
        }
    }

    #[test]
    fn select_all_ones(len in 1usize..1000) {
        let bv = BitVec::ones(len);

        for k in 0..len {
            prop_assert_eq!(bv.select(k), Some(k));
        }
    }

    #[test]
    fn rank_diff_equals_bit(bytes in prop::collection::vec(any::<u8>(), 1..100)) {
        let bv = BitVec::from_bytes_le(&bytes);

        if bv.len() > 1 {
            for i in 0..bv.len() - 1 {
                let diff = bv.rank(i + 1) - bv.rank(i);
                let bit_val = if bv.get(i + 1) { 1 } else { 0 };
                prop_assert_eq!(diff, bit_val);
            }
        }
    }
}

/// Mutation applied between rank/select queries.
#[derive(Debug, Clone)]
enum Mutation {
    Set(usize, bool),
    Push(bool),
    Pop,
    And(Vec<bool>),
    Or(Vec<bool>),
    Xor(Vec<bool>),
    Not,
    ShiftLeft(usize),
    ShiftRight(usize),
    Resize(usize, bool),
    Clear,
    BitSliceMutFill(usize, usize),
    BitReverse,
    Polar { inverse: bool },
    WriteBits(usize, Vec<bool>),
    CopyBits(usize, usize, Vec<bool>),
}

fn mutation_strategy() -> impl Strategy<Value = Mutation> {
    let mask = prop::collection::vec(any::<bool>(), 0..130);
    prop_oneof![
        (0usize..200, any::<bool>()).prop_map(|(i, b)| Mutation::Set(i, b)),
        any::<bool>().prop_map(Mutation::Push),
        Just(Mutation::Pop),
        mask.clone().prop_map(Mutation::And),
        mask.clone().prop_map(Mutation::Or),
        mask.prop_map(Mutation::Xor),
        Just(Mutation::Not),
        (0usize..140).prop_map(Mutation::ShiftLeft),
        (0usize..140).prop_map(Mutation::ShiftRight),
        (0usize..200, any::<bool>()).prop_map(|(n, b)| Mutation::Resize(n, b)),
        Just(Mutation::Clear),
        (0usize..200, 0usize..200).prop_map(|(a, b)| Mutation::BitSliceMutFill(a, b)),
        Just(Mutation::BitReverse),
        any::<bool>().prop_map(|inverse| Mutation::Polar { inverse }),
        (0usize..200, prop::collection::vec(any::<bool>(), 0..130))
            .prop_map(|(offset, bits)| Mutation::WriteBits(offset, bits)),
        (
            0usize..200,
            0usize..130,
            prop::collection::vec(any::<bool>(), 0..130)
        )
            .prop_map(|(offset, source_offset, bits)| Mutation::CopyBits(
                offset,
                source_offset,
                bits
            )),
    ]
}

fn apply(bv: &mut BitVec, reference: &mut Vec<bool>, m: &Mutation) {
    let n = reference.len();
    let from_mask =
        |mask: &[bool]| -> Vec<bool> { (0..n).map(|i| *mask.get(i).unwrap_or(&false)).collect() };
    match m {
        Mutation::Set(i, b) if n > 0 => {
            let i = i % n;
            bv.set(i, *b);
            reference[i] = *b;
        }
        Mutation::Set(..) => {}
        Mutation::Push(b) => {
            bv.push_bit(*b);
            reference.push(*b);
        }
        Mutation::Pop => {
            assert_eq!(bv.pop_bit(), reference.pop());
        }
        Mutation::And(mask) => {
            let m = from_mask(mask);
            bv.and_into(&bitvec_from_bits(&m));
            reference.iter_mut().zip(&m).for_each(|(r, &x)| *r &= x);
        }
        Mutation::Or(mask) => {
            let m = from_mask(mask);
            bv.or_into(&bitvec_from_bits(&m));
            reference.iter_mut().zip(&m).for_each(|(r, &x)| *r |= x);
        }
        Mutation::Xor(mask) => {
            let m = from_mask(mask);
            bv.xor_into(&bitvec_from_bits(&m));
            reference.iter_mut().zip(&m).for_each(|(r, &x)| *r ^= x);
        }
        Mutation::Not => {
            bv.not_into();
            reference.iter_mut().for_each(|r| *r = !*r);
        }
        Mutation::ShiftLeft(k) => {
            bv.shift_left(*k);
            let old = reference.clone();
            for (i, r) in reference.iter_mut().enumerate() {
                *r = i >= *k && old[i - *k];
            }
        }
        Mutation::ShiftRight(k) => {
            bv.shift_right(*k);
            let old = reference.clone();
            for (i, r) in reference.iter_mut().enumerate() {
                *r = old.get(i + *k).copied().unwrap_or(false);
            }
        }
        Mutation::Resize(len, fill) => {
            bv.resize(*len, *fill);
            reference.resize(*len, *fill);
        }
        Mutation::Clear => {
            bv.clear();
            reference.clear();
        }
        Mutation::BitSliceMutFill(a, b) => {
            let (lo, hi) = (a.min(b).min(&n), a.max(b).min(&n));
            let (lo, hi) = (*lo, *hi);
            let mut view = bv.bit_slice_mut(lo..hi);
            for i in 0..hi - lo {
                view.set(i, true);
            }
            reference[lo..hi].iter_mut().for_each(|r| *r = true);
        }
        Mutation::BitReverse => {
            let p = if n == 0 {
                0
            } else {
                1usize << (usize::BITS - 1 - n.leading_zeros())
            };
            bv.bit_reverse_into(p);
            let width = p.trailing_zeros();
            let old = reference.clone();
            for (i, &bit) in old[..p].iter().enumerate().filter(|_| p > 1) {
                reference[i.reverse_bits() >> (usize::BITS - width)] = bit;
            }
        }
        Mutation::Polar { inverse } => {
            let p = if n == 0 {
                0
            } else {
                1usize << (usize::BITS - 1 - n.leading_zeros())
            };
            if p > 0 {
                if *inverse {
                    bv.polar_transform_inverse_into(p);
                } else {
                    bv.polar_transform_into(p);
                }
                for stride in
                    std::iter::successors(Some(1usize), |s| Some(s * 2)).take_while(|&s| s < p)
                {
                    for i in (0..p).step_by(2 * stride) {
                        for j in 0..stride {
                            reference[i + j + stride] ^= reference[i + j];
                        }
                    }
                }
            }
        }
        Mutation::WriteBits(offset, bits) => {
            let offset = offset % (n + 1);
            let len = bits.len().min(n - offset);
            bv.write_bits(offset, bitvec_from_bits(bits).words(), len);
            reference[offset..offset + len].copy_from_slice(&bits[..len]);
        }
        Mutation::CopyBits(offset, source_offset, bits) => {
            let offset = offset % (n + 1);
            let source_offset = source_offset % (bits.len() + 1);
            let len = (bits.len() - source_offset).min(n - offset);
            bv.copy_bits(offset, &bitvec_from_bits(bits), source_offset, len);
            reference[offset..offset + len]
                .copy_from_slice(&bits[source_offset..source_offset + len]);
        }
    }
}

fn check_queries(bv: &BitVec, reference: &[bool]) -> Result<(), TestCaseError> {
    prop_assert_eq!(bv.len(), reference.len());
    check_padding(bv, "interleaved mutation")?;
    let mut ones = 0usize;
    let mut positions = Vec::new();
    for (i, &b) in reference.iter().enumerate() {
        if b {
            ones += 1;
            positions.push(i);
        }
        prop_assert_eq!(bv.rank(i), ones, "rank({})", i);
    }
    for (k, &p) in positions.iter().enumerate() {
        prop_assert_eq!(bv.select(k), Some(p), "select({})", k);
    }
    prop_assert_eq!(bv.select(positions.len()), None);
    Ok(())
}

proptest! {
    #[test]
    fn rank_select_track_interleaved_mutations(
        start_len in prop_oneof![prop::sample::select(WORD_BOUNDARIES.to_vec()), 0usize..200],
        seed_bits in prop::collection::vec(any::<bool>(), 200),
        mutations in prop::collection::vec(mutation_strategy(), 1..12),
    ) {
        let mut reference: Vec<bool> = seed_bits[..start_len].to_vec();
        let mut bv = bitvec_from_bits(&reference);

        check_queries(&bv, &reference)?;
        for m in &mutations {
            apply(&mut bv, &mut reference, m);
            check_queries(&bv, &reference)?;
        }
    }

    #[test]
    fn constructors_keep_zero_padding(len in 0usize..200, words in any::<[u64; 4]>()) {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let source = BitVec::from_bytes_le(&bytes);
        for len in WORD_BOUNDARIES.into_iter().chain([len]) {
            let mut dirty = words;
            // Set the first discarded bit, even when every generated word is zero.
            dirty[len / 64] |= 1 << (len % 64);
            for (constructor, bv) in [
                ("new", BitVec::new()),
                ("with_capacity", BitVec::with_capacity(len)),
                ("zeros", BitVec::zeros(len)),
                ("ones", BitVec::ones(len)),
                ("from_words", BitVec::from_words(dirty.to_vec(), len)),
                ("from_bytes_le", BitVec::from_bytes_le(&bytes[..len.div_ceil(8)])),
                ("from_bitslice", BitVec::from_bitslice(source.bit_slice(1..1 + len))),
            ] {
                check_padding(&bv, constructor)?;
            }
        }
    }

    #[cfg(feature = "rand")]
    #[test]
    fn random_construction_and_fill_keep_zero_padding(len in 0usize..200, seed in any::<u64>()) {
        use rand::rngs::mock::StepRng;

        let mut ones = StepRng::new(u64::MAX, 0);
        for len in WORD_BOUNDARIES.into_iter().chain([len]) {
            check_padding(&BitVec::random(len, &mut ones), "random")?;
            check_padding(&BitVec::random_seeded(len, seed), "random_seeded")?;
            for p in [0.0, 0.25, 0.5, 1.0] {
                check_padding(&BitVec::random_with_probability(len, p, &mut ones), "random_with_probability")?;
            }
            let mut bv = BitVec::zeros(len);
            bv.fill_random(&mut ones);
            check_padding(&bv, "fill_random")?;
        }
    }

    #[test]
    fn inversion_and_append_round_trip(
        len in 0usize..200,
        words in any::<[u64; 4]>(),
        bit in any::<bool>(),
    ) {
        for len in WORD_BOUNDARIES.into_iter().chain([len]) {
            let original = BitVec::from_words(words.to_vec(), len);
            let mut bv = original.clone();
            bv.not_into();
            check_padding(&bv, "first inversion")?;
            bv.not_into();
            check_padding(&bv, "second inversion")?;
            prop_assert_eq!(&bv, &original);

            bv.push_bit(bit);
            check_padding(&bv, "push")?;
            prop_assert_eq!(bv.pop_bit(), Some(bit));
            check_padding(&bv, "pop")?;
            prop_assert_eq!(&bv, &original);
        }
    }

    #[test]
    fn opposite_shifts_recover_only_bits_not_discarded(
        len in 0usize..200,
        words in any::<[u64; 4]>(),
        k in 0usize..240,
    ) {
        for len in WORD_BOUNDARIES.into_iter().chain([len]) {
            let original = BitVec::from_words(words.to_vec(), len);
            let bits: Vec<bool> = (0..len).map(|i| original.get(i)).collect();
            for k in WORD_BOUNDARIES.into_iter().chain([k, len, len + 1]) {
                // Each first shift loses at most len bits. Its inverse shift
                // returns the surviving bits to their original indices.
                let discarded = k.min(len);
                let mut high_zero = bits.clone();
                high_zero[len - discarded..].fill(false);
                let mut bv = original.clone();
                bv.shift_left(k);
                check_padding(&bv, "shift left")?;
                bv.shift_right(k);
                check_padding(&bv, "left then right")?;
                prop_assert_eq!(bv, bitvec_from_bits(&high_zero), "length {}, shift {}", len, k);

                let mut low_zero = bits.clone();
                low_zero[..discarded].fill(false);
                let mut bv = original.clone();
                bv.shift_right(k);
                check_padding(&bv, "shift right")?;
                bv.shift_left(k);
                check_padding(&bv, "right then left")?;
                prop_assert_eq!(bv, bitvec_from_bits(&low_zero), "length {}, shift {}", len, k);
            }
        }
    }

    #[test]
    fn polar_butterfly_is_its_own_inverse(
        len in 0usize..200,
        words in any::<[u64; 4]>(),
    ) {
        for len in WORD_BOUNDARIES.into_iter().chain([len]) {
            let original = BitVec::from_words(words.to_vec(), len);
            for n in std::iter::successors(Some(1), |n| Some(n * 2)).take_while(|&n| n <= len) {
                let mut bv = original.clone();
                bv.polar_transform_into(n);
                check_padding(&bv, "first polar transform")?;
                prop_assert!((n..len).all(|i| bv.get(i) == original.get(i)));
                bv.polar_transform_into(n);
                check_padding(&bv, "second polar transform")?;
                prop_assert_eq!(&bv, &original, "length {}, prefix {}", len, n);
            }
        }
    }
}

#[test]
fn bitvec_rank_select_at_word_boundaries() {
    for len in WORD_BOUNDARIES {
        for reference in [
            vec![false; len],
            vec![true; len],
            (0..len).map(|i| i % 2 == 0).collect(),
            (0..len).map(|i| i == 63 || i == 64).collect(),
        ] {
            let bv = bitvec_from_bits(&reference);
            check_queries(&bv, &reference).unwrap_or_else(|error| panic!("length {len}: {error}"));
            for k in reference.iter().filter(|&&bit| bit).count() + 1..=len {
                assert_eq!(bv.select(k), None, "length {len}, select({k})");
            }
        }
    }
}

#[test]
fn rank_after_write_bits_sees_the_written_bits_at_the_word_boundaries() {
    for len in WORD_BOUNDARIES {
        for &offset in WORD_BOUNDARIES.iter().filter(|&&offset| offset <= len) {
            let mut reference = vec![false; len];
            let mut bv = BitVec::zeros(len);
            // The query builds the index the write must then discard.
            check_queries(&bv, &reference).expect("queries before the write");
            let run = len - offset;
            // Ones past the run, which the write must leave out of the padding.
            let source = vec![u64::MAX; run.div_ceil(64) + 1];
            bv.write_bits(offset, &source, run);
            reference[offset..].fill(true);
            check_queries(&bv, &reference)
                .unwrap_or_else(|error| panic!("length {len}, offset {offset}: {error}"));
        }
    }
}
