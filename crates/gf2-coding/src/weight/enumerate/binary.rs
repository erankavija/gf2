const LOW_ROWS: usize = 3;
const OFFSETS: usize = 1 << LOW_ROWS;
const BINS: usize = u64::BITS as usize + 1;
type Counts = [u64; BINS];

pub(super) fn single_word(rows: &[u64], n: usize) -> Vec<u128> {
    let mut counts = [0; BINS];
    if rows.len() < LOW_ROWS {
        let mut word = 0u64;
        counts[0] = 1;
        for step in 1usize..1 << rows.len() {
            word ^= rows[step.trailing_zeros() as usize];
            counts[word.count_ones() as usize] += 1;
        }
    } else {
        let (low, high) = rows.split_at(LOW_ROWS);
        let mut masks = [0; OFFSETS];
        for i in 1usize..masks.len() {
            masks[i] = masks[i - 1] ^ low[i.trailing_zeros() as usize];
        }
        counts = enumerate(&masks, high);
    }
    counts[..=n].iter().map(|&x| u128::from(x)).collect()
}

fn enumerate(masks: &[u64; OFFSETS], high: &[u64]) -> Counts {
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
                    .map(|i| cosets(masks, high, start(i), start(i + 1)))
                    .reduce_with(|a, b| std::array::from_fn(|w| a[w] + b[w]))
                    .expect("nonempty partition");
            }
        }
    }
    cosets(masks, high, 0, groups)
}

// The low rows produce a Gray table of coset offsets. Separate bin arrays
// break dependencies between nearby writes of the same weight.
fn cosets(masks: &[u64; OFFSETS], high: &[u64], start: u64, end: u64) -> Counts {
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
