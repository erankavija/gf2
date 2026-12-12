pub(super) const MAX_LOW_ROWS: usize = 4;
const BINS: usize = u64::BITS as usize + 1;
type Counts = [u64; BINS];

pub(super) fn default_low_rows() -> usize {
    // Each low row doubles the number of masks sharing one cache line.
    let masks = gf2_core::tuning::host_caches().line / size_of::<u64>();
    (masks.max(1).ilog2() as usize).min(MAX_LOW_ROWS)
}

pub(super) fn single_word(rows: &[u64], n: usize, low_rows: usize) -> Vec<u128> {
    let counts = match low_rows.min(rows.len()) {
        0 => enumerate::<1>(rows),
        1 => enumerate::<2>(rows),
        2 => enumerate::<4>(rows),
        3 => enumerate::<8>(rows),
        MAX_LOW_ROWS => enumerate::<16>(rows),
        _ => unreachable!("validated binary grouping"),
    };
    counts[..=n].iter().map(|&x| u128::from(x)).collect()
}

fn enumerate<const OFFSETS: usize>(rows: &[u64]) -> Counts {
    let (low, high) = rows.split_at(OFFSETS.ilog2() as usize);
    let mut masks = [0; OFFSETS];
    for i in 1usize..OFFSETS {
        masks[i] = masks[i - 1] ^ low[i.trailing_zeros() as usize];
    }
    let groups = 1u64 << high.len();
    #[cfg(feature = "parallel")]
    if let Ok(total) = usize::try_from(groups) {
        use gf2_core::compute::partition_offset;
        use rayon::prelude::*;

        // Give each counter at least a coset of work per partition.
        if total >= 2 * BINS {
            let tasks = rayon::current_num_threads().min(total / BINS);
            if tasks > 1 {
                let start = |i| partition_offset(total, tasks, i) as u64;
                return (0..tasks)
                    .into_par_iter()
                    .map(|i| cosets(&masks, high, start(i), start(i + 1)))
                    .reduce_with(|a, b| std::array::from_fn(|w| a[w] + b[w]))
                    .expect("nonempty partition");
            }
        }
    }
    cosets(&masks, high, 0, groups)
}

// The low rows produce a Gray table of coset offsets. Separate bin arrays
// break dependencies between nearby writes of the same weight.
fn cosets<const OFFSETS: usize>(
    masks: &[u64; OFFSETS],
    high: &[u64],
    start: u64,
    end: u64,
) -> Counts {
    let mut lanes = [[0u64; BINS]; OFFSETS];
    let mut word = 0u64;
    let mut gray = start ^ (start >> 1);
    while gray != 0 {
        word ^= high[gray.trailing_zeros() as usize];
        gray &= gray - 1;
    }
    let mut visit = |word: u64| {
        for (bins, &mask) in lanes.iter_mut().zip(masks) {
            bins[(word ^ mask).count_ones() as usize] += 1;
        }
    };
    visit(word);
    for step in start + 1..end {
        word ^= high[step.trailing_zeros() as usize];
        visit(word);
    }
    std::array::from_fn(|w| lanes.iter().map(|lane| lane[w]).sum())
}
