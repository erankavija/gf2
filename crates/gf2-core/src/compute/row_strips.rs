//! Row strips of a product on the current Rayon pool: the requested route and
//! the condition under which handing strips to the pool pays.

/// Route of a product over its output rows.
pub(crate) enum RowStrips {
    /// The calling thread computes every row.
    Serial,
    /// The product selects its strips for the current pool.
    #[cfg(feature = "parallel")]
    Automatic,
    /// One strip per worker, for tests of the parallel route.
    #[cfg(all(feature = "parallel", any(test, feature = "test-support")))]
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

    /// Whether the work that leaves the caller exceeds the hand-over,
    /// `work * (total - heaviest) / total > h * workers * l1d`.
    ///
    /// `work` is the cost of the operation as the bytes of L1d reads that take
    /// the same time. An operation that reads tables passes the bytes it reads;
    /// one that computes more per byte states its factor from its own operation
    /// count. The heaviest strip carries `heaviest` of the `total` weight; `n`
    /// strips of equal weight are `total = n`, `heaviest = 1`. The right side is
    /// a model of the cost of using the pool: one L1d of reads per worker for
    /// each of the `h` hand-overs the call pays, see [`Self::hand_overs`].
    ///
    /// Requires `heaviest <= total`. Both sides are scaled by `total`; operands
    /// that fit in memory bound the products far below `u128`.
    pub(crate) fn split_pays(
        self,
        work: u128,
        total: u128,
        heaviest: u128,
        workers: usize,
        l1d: usize,
    ) -> bool {
        let hand_over = self.hand_overs() * workers as u128 * l1d as u128;
        work * (total - heaviest) > hand_over * total
    }
}
