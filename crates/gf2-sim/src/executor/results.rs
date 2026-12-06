//! [`SimulationResults`] — the aggregate outcome of a [`Pipeline`](crate::Pipeline)
//! run.

use crate::parallel::WorkerCounters;
use crate::EsN0Db;

/// The aggregate result of one SNR point.
///
/// `fer` / `frames` / `errors` / `mean_iters` are byte-identical across worker
/// counts at a fixed seed (and, for the hybrid path, run-to-run).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnrPointResult {
    /// The Es/N0 (dB) this point ran at.
    pub es_n0_db: EsN0Db,
    /// Frame error rate (`errors / frames`).
    pub fer: f64,
    /// Frames simulated at this point.
    pub frames: u64,
    /// **Frame**-error count (frames whose decoded BBFRAME differs from the
    /// transmitted one) — the `WorkerCounters::errors` semantics, not a bit
    /// count.
    pub errors: u64,
    /// Mean decoder iterations per frame (`total_iterations / frames`).
    pub mean_iters: f64,
    /// Total information bits compared across all frames.
    pub total_bits: u64,
    /// Total information-bit errors across all frames.
    pub total_bit_errors: u64,
    /// Total decoder iterations across all frames.
    pub total_iterations: u64,
}

impl SnrPointResult {
    /// Builds a point result from its Es/N0 (dB) and aggregated
    /// [`WorkerCounters`]; the single conversion point for every column.
    #[must_use]
    pub fn from_counters(es_n0_db: EsN0Db, counters: WorkerCounters) -> Self {
        Self {
            es_n0_db,
            fer: counters.fer(),
            frames: counters.frames,
            errors: counters.errors,
            mean_iters: counters.mean_iters(),
            total_bits: counters.total_bits,
            total_bit_errors: counters.total_bit_errors,
            total_iterations: counters.total_iterations,
        }
    }
}

/// The aggregate result of a full [`Pipeline`](crate::Pipeline) run: one
/// [`SnrPointResult`] per simulated Es/N0 point, in sweep order.
#[derive(Debug, Clone, PartialEq)]
pub struct SimulationResults {
    /// One result per SNR point, in `es_n0_points_db` order.
    pub per_point: Vec<SnrPointResult>,
}

impl SimulationResults {
    /// An empty result set (no SNR points run).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            per_point: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_counters_projects_ssot_columns() {
        let mut c = WorkerCounters::default();
        c.record_frame(true, 10, 100, 5);
        c.record_frame(false, 2, 100, 0);
        c.record_frame(false, 4, 100, 0);
        let r = SnrPointResult::from_counters(EsN0Db(7.0), c);
        assert_eq!(r.frames, 3);
        assert_eq!(r.errors, 1);
        assert_eq!(r.total_bit_errors, 5);
        assert_eq!(r.total_iterations, 16);
        assert!((r.fer - 1.0 / 3.0).abs() < 1e-12);
        assert!((r.mean_iters - 16.0 / 3.0).abs() < 1e-12);
        assert!((r.es_n0_db.0 - 7.0).abs() < 1e-12);
    }

    #[test]
    fn test_empty_results_have_no_points() {
        assert!(SimulationResults::empty().per_point.is_empty());
    }
}
