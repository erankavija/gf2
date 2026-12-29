//! Run configuration of a [`Pipeline`](crate::Pipeline).

use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use gf2_coding::simulation::SimulationConfig;

use crate::{parallel::StopRule, EsN0Db};

/// Configuration for a [`Pipeline`](crate::Pipeline) run.
///
/// Use [`Self::from_simulation_config`] to convert an information-bit SNR sweep.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    /// Base seed of the sweep. With a point's Es/N0 it keys the ChaCha20
    /// stream of the point ([`point_key`](crate::parallel::point_key)), so a
    /// value listed twice in `es_n0_points_db` gives equal counts.
    pub seed: u64,
    /// The Es/N0 points (in dB) to simulate.
    pub es_n0_points_db: Vec<EsN0Db>,
    /// Frame-error target per SNR point, applied by [`StopRule`]. Zero
    /// disables early stopping.
    pub target_errors: u64,
    /// Maximum number of frames to simulate per SNR point.
    pub max_frames: u64,
    /// Within-SNR heartbeat / checkpoint cadence, in frames.
    ///
    /// A value of `0` disables periodic checkpoints. The runner still
    /// checkpoints on completion or interrupt.
    pub heartbeat_every_frames: u64,
    /// Optional directory for per-SNR checkpoint files.
    pub checkpoint_dir: Option<PathBuf>,
    /// Optional path for JSON-lines tracing output.
    pub tracing_log_path: Option<PathBuf>,
    /// Number of parallel workers.
    pub parallelism: NonZeroUsize,
    /// When set, the hybrid executor offloads GPU-capable stages to the HIP
    /// device; when unset, every stage runs on the CPU.
    ///
    /// Without the `hip` Cargo feature, or when no HIP stream pool can be
    /// built, a set flag logs a `tracing::warn!` and the CPU path runs.
    pub gpu_enabled: bool,
    /// When set, GPU out-of-memory is promoted to a fatal error instead of
    /// falling back to the CPU stage.
    pub strict_gpu: bool,
    /// Directory for JSON hard-fail diagnostic dumps (one file per fatal GPU
    /// stage event, written atomically via a `.tmp` sibling + rename).
    ///
    /// `None` selects
    /// [`default_dump_dir`](crate::executor::failure::default_dump_dir).
    pub diagnostic_dump_dir: Option<PathBuf>,
    /// Test-only GPU out-of-memory fault injection.
    ///
    /// `Some(m)` makes the GPU LDPC dispatch raise
    /// `RecoverableError::OutOfMemory` instead of launching the kernel: the
    /// topology executor on each frame whose global index `g` satisfies
    /// `g % m == 0`, the scheduler and the checkpointed sweep on each batch
    /// whose first global frame index does.
    /// All three paths use the CPU fallback, or promote OOM to a
    /// fatal error under `strict_gpu`. The modulus is part of the
    /// checkpoint identity.
    pub inject_gpu_oom_modulus: Option<NonZeroU64>,
    /// Caller-owned interrupt request, read at chunk and GPU-batch boundaries.
    ///
    /// Once it is `true`, the checkpointed runners flush a resumable
    /// checkpoint and return with `interrupted = true`. The runners never
    /// clear it. A binary that handles SIGINT sets it from its handler; the
    /// library installs no signal handler. Clones of a configuration share
    /// the token, and it is not part of the checkpoint identity.
    pub interrupt: Arc<AtomicBool>,
}

impl PipelineConfig {
    /// The [`StopRule`] of every SNR point: `max_frames` and `target_errors`.
    #[must_use]
    pub fn stop_rule(&self) -> StopRule {
        StopRule {
            max_frames: self.max_frames,
            target_errors: self.target_errors,
        }
    }

    pub(crate) fn sweep_chunk_frames(&self) -> usize {
        self.stop_rule().check_interval(self.heartbeat_every_frames)
    }

    pub(crate) fn checkpoint_chunk_frames(&self, alignment: usize) -> usize {
        if self.target_errors > 0 || self.heartbeat_every_frames == 0 {
            return self.sweep_chunk_frames();
        }

        // Without an error target, checkpoint-only boundaries can align to
        // whole GPU batches without changing the stopping rule.
        usize::try_from(self.heartbeat_every_frames)
            .unwrap_or(usize::MAX)
            .div_ceil(alignment)
            .saturating_mul(alignment)
    }

    /// Builds a pipeline configuration from an information-bit SNR sweep.
    ///
    /// Converts its points with the code rate and coded bits per symbol.
    /// A missing RNG seed maps to seed zero. The configuration shares the
    /// sweep's [`interrupt`](SimulationConfig::interrupt) token. It holds
    /// neither the iteration cap nor the [`link`](SimulationConfig::link), which
    /// [`kernel_config_hash`](crate::snr_checkpoint::kernel_config_hash) takes.
    pub fn from_simulation_config(
        c: &SimulationConfig,
        code_rate: f64,
        bits_per_symbol: usize,
    ) -> Self {
        Self {
            seed: c.rng_seed.unwrap_or(0),
            es_n0_points_db: c
                .eb_n0_points_db
                .iter()
                .map(|&point| point.to_es_n0_db(bits_per_symbol, code_rate))
                .collect(),
            target_errors: c.min_errors as u64,
            max_frames: c.max_frames as u64,
            heartbeat_every_frames: c.heartbeat_every_frames.unwrap_or(0) as u64,
            checkpoint_dir: c.checkpoint_dir.clone(),
            tracing_log_path: c.tracing_log_path.clone(),
            parallelism: NonZeroUsize::new(1).expect("1 is non-zero"),
            gpu_enabled: false,
            strict_gpu: false,
            diagnostic_dump_dir: None,
            inject_gpu_oom_modulus: None,
            interrupt: Arc::clone(&c.interrupt),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_coding::{simulation::SimulationConfig, EbN0Db};
    use std::num::NonZeroUsize;
    use std::path::PathBuf;

    #[test]
    fn test_from_simulation_config_maps_all_fields() {
        let sc = SimulationConfig {
            rng_seed: Some(42),
            eb_n0_points_db: vec![EbN0Db(3.0), EbN0Db(4.0), EbN0Db(5.0)],
            min_errors: 50,
            max_frames: 10000,
            max_decoder_iterations: 50,
            link: None,
            heartbeat_every_frames: Some(100),
            checkpoint_dir: Some(PathBuf::from("/tmp/cp")),
            tracing_log_path: Some(PathBuf::from("/tmp/trace.json")),
            output_path: None,
            interrupt: Default::default(),
        };
        let pc = PipelineConfig::from_simulation_config(&sc, 0.5, 4);
        assert_eq!(pc.seed, 42);
        assert_eq!(pc.es_n0_points_db.len(), 3);
        for (actual, eb_n0_db) in pc.es_n0_points_db.iter().zip([3.0, 4.0, 5.0]) {
            assert!((actual.0 - (eb_n0_db + 10.0 * 2.0_f64.log10())).abs() < 1e-12);
        }
        assert_eq!(pc.target_errors, 50);
        assert_eq!(pc.max_frames, 10000);
        assert_eq!(pc.heartbeat_every_frames, 100);
        assert_eq!(pc.checkpoint_dir, Some(PathBuf::from("/tmp/cp")));
        assert_eq!(pc.tracing_log_path, Some(PathBuf::from("/tmp/trace.json")));
        assert_eq!(pc.parallelism, NonZeroUsize::new(1).unwrap());
        assert!(!pc.gpu_enabled);
        assert!(!pc.strict_gpu);
        assert!(pc.diagnostic_dump_dir.is_none());
        assert!(pc.inject_gpu_oom_modulus.is_none());
    }

    #[test]
    fn test_from_simulation_config_none_seed_defaults_to_zero() {
        let sc = SimulationConfig {
            rng_seed: None,
            eb_n0_points_db: vec![],
            min_errors: 0,
            max_frames: 0,
            max_decoder_iterations: 0,
            link: None,
            heartbeat_every_frames: None,
            checkpoint_dir: None,
            tracing_log_path: None,
            output_path: None,
            interrupt: Default::default(),
        };
        let pc = PipelineConfig::from_simulation_config(&sc, 0.5, 4);
        assert_eq!(pc.seed, 0);
        assert_eq!(pc.heartbeat_every_frames, 0);
    }
}
