//! Row strips of a product on the current Rayon pool: the requested route and
//! the condition under which handing strips to the pool pays.

/// Threads of a product that splits over its output rows. The result does not
/// depend on the choice. Without the `parallel` feature every choice is
/// [`Serial`](Self::Serial).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowStrips {
    /// Follow ordinary dispatch, which splits on the current Rayon pool where
    /// the work that leaves the caller exceeds the cost of handing it over.
    #[default]
    Automatic,
    /// Compute every row on the calling thread.
    Serial,
    /// Bypass the cost check and plan up to one strip per pool worker.
    /// Row boundaries and uneven weights can leave fewer strips, even one.
    /// Rayon decides how many workers execute them.
    Rayon,
}

/// Where a product is called from.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Caller {
    /// A worker of the current pool, which runs strips itself.
    PoolWorker,
    /// A thread outside the pool, which sleeps until the strips are done.
    OutsidePool,
}

#[cfg(feature = "parallel")]
impl Caller {
    pub(crate) fn current() -> Self {
        match rayon::current_thread_index() {
            Some(_) => Self::PoolWorker,
            None => Self::OutsidePool,
        }
    }

    /// Hand-overs a split product pays before it gains, as the cost model counts
    /// them: waking the workers and waiting for the last strip, and outside the
    /// pool also the caller's own wake-up.
    fn hand_overs(self) -> u128 {
        match self {
            Self::PoolWorker => 2,
            Self::OutsidePool => 3,
        }
    }

    /// Like [`Self::split_pays`] for uniform entries costing `units` cache lines
    /// each. Cancel the total weight first: scaling by it can overflow even
    /// when the work fits. Requires `heaviest <= total`.
    pub(crate) fn uniform_split_pays(
        self,
        total: usize,
        heaviest: usize,
        units: usize,
        workers: usize,
        caches: super::HostCaches,
        operand_cost: u128,
    ) -> bool {
        let saved = (total - heaviest) as u128 * units as u128;
        let line = caches.line as u128;
        let cost = (self.hand_overs() * caches.l1d as u128).saturating_add(operand_cost);
        let workers = workers as u128;
        match (saved.checked_mul(line), cost.checked_mul(workers)) {
            (Some(work), Some(overhead)) => work > overhead,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => {
                // Both byte counts overflow, hence line > 0. The remainder
                // and the worker count each fit in usize.
                let threshold = (cost / line)
                    .saturating_mul(workers)
                    .saturating_add(cost % line * workers / line);
                saved > threshold
            }
        }
    }

    /// Whether the work that leaves the caller exceeds the hand-over,
    /// `work * (total - heaviest) / total > h * workers * l1d`.
    ///
    /// `work` is the cost of the operation as the bytes of L1d reads that take
    /// the same time. For a fractional charge, both `work` and `l1d` are scaled
    /// by its denominator. The heaviest strip carries `heaviest` of the `total`
    /// weight. With `n` strips of equal weight, `total = n` and `heaviest = 1`.
    /// Using the pool costs one L1d of reads per worker for each of the `h`
    /// hand-overs the call pays, see [`Self::hand_overs`].
    ///
    /// Requires `heaviest <= total` and `h * workers * l1d * total < u128::MAX`.
    /// The Rayon pool bounds the worker and strip counts below 2^16. An L1d
    /// size fits in 64 bits, and M4RM lookup charges have denominators below
    /// 2^30. With `h < 4` the right side fits, so saturation on the left
    /// preserves the strict comparison.
    pub(crate) fn split_pays(
        self,
        work: u128,
        total: u128,
        heaviest: u128,
        workers: usize,
        l1d: u128,
    ) -> bool {
        let hand_over = self.hand_overs() * workers as u128 * l1d;
        work.saturating_mul(total - heaviest) > hand_over * total
    }
}

#[cfg(all(test, feature = "parallel"))]
mod tests {
    use super::Caller;
    use crate::compute::HostCaches;

    fn caches(l1d: usize, line: usize) -> HostCaches {
        HostCaches { l1d, line, l2: 0 }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn uniform_split_cancels_total_before_scaling() {
        let total = 1 << 46;
        for caller in [Caller::PoolWorker, Caller::OutsidePool] {
            assert!(caller.uniform_split_pays(total, total / 2, 1 << 32, 2, caches(32768, 64), 0));
        }
    }

    #[test]
    fn uniform_split_matches_exact_byte_costs() {
        for (caller, h) in [(Caller::PoolWorker, 2), (Caller::OutsidePool, 3)] {
            for total in 0..=12 {
                for heaviest in 0..=total {
                    for units in 0..=8 {
                        for line in [0, 1, 4, 7] {
                            for shared in [0, 4, 9, 12] {
                                assert_eq!(
                                    caller.uniform_split_pays(
                                        total,
                                        heaviest,
                                        units,
                                        2,
                                        caches(9, line),
                                        shared as u128
                                    ),
                                    (total - heaviest) * units * line > 2 * (h * 9 + shared)
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn uniform_split_compares_large_byte_costs_exactly() {
        let max = usize::MAX;
        for (caller, h) in [(Caller::PoolWorker, 2), (Caller::OutsidePool, 3)] {
            assert!(caller.uniform_split_pays(max, 1, max, 2, caches(1, 64), 0));
            assert!(!caller.uniform_split_pays(2, 1, 1, max, caches(max, 64), 0));
            assert!(caller.uniform_split_pays(max, 0, max, max, caches(max - 1, h), 0));
            assert!(!caller.uniform_split_pays(max, 1, max, max, caches(max, h), 0));
            for line in [h - 1, h, h + 1] {
                assert_eq!(
                    caller.uniform_split_pays(max, 0, max, max, caches(max, line), 0),
                    line > h
                );
            }
        }
    }
}
