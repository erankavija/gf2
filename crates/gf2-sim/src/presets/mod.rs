//! Typestate preset builders for standard pipelines: a preset assembles one
//! standard's BICM chain over [`Chain`](crate::graph::Chain) and emits a
//! validated [`Pipeline`](crate::Pipeline). [`dvb_t2`] builds the DVB-T2 BICM
//! chain (`@/citation/Etsi2015`) and [`nr_5g`] the 5G NR LDPC chain
//! (`@/citation/ThreeGpp2017`).
//!
//! # Typestate
//!
//! Each builder is generic over a zero-sized state type: a required setter
//! exists only on the state that accepts it next and returns the builder in the
//! following state, so an out-of-order call is a compile error and only the
//! terminal `Ready` state exposes `build()` and the sweep setters. The decoder
//! and demapper can be overridden before selecting the channel.
//!
//! Both presets start with a short sweep at the channel's Es/N0. Use the
//! sweep setters to specify the points, frame-error target and frame cap.
//! The worker count defaults to the host's available parallelism or one
//! worker if it cannot be determined.

use crate::EsN0Db;
use std::num::NonZeroUsize;

use gf2_coding::modem::DemapMethod;

use crate::channels::Awgn;
use crate::error::BuildError;
use crate::stage::{erase, AnyStage};
use crate::PipelineConfig;

const DEFAULT_DEMAP: DemapMethod = DemapMethod::MaxLog;

fn default_run_config(es_n0_db: EsN0Db) -> PipelineConfig {
    PipelineConfig {
        seed: 0,
        es_n0_points_db: vec![es_n0_db],
        // A small preview budget; estimation runs choose their own stopping rule.
        target_errors: 4,
        max_frames: 8,
        heartbeat_every_frames: 0,
        checkpoint_dir: None,
        tracing_log_path: None,
        parallelism: std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN),
        gpu_enabled: false,
        strict_gpu: false,
        diagnostic_dump_dir: None,
        inject_gpu_oom_modulus: None,
        interrupt: Default::default(),
    }
}

/// The channel a preset inserts between the forward (transmit) and inverse
/// (receive) halves of its BICM chain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Channel {
    /// An AWGN channel at the given Es/N0 (dB).
    Awgn {
        /// Channel Es/N0 in dB.
        es_n0_db: EsN0Db,
    },
}

impl Channel {
    /// An AWGN channel at the given Es/N0 (dB).
    #[must_use]
    pub fn awgn(es_n0_db: EsN0Db) -> Self {
        Self::Awgn { es_n0_db }
    }

    fn into_stage(self, bits_per_symbol: usize) -> Box<dyn AnyStage> {
        match self {
            Self::Awgn { es_n0_db } => erase(Awgn::new(es_n0_db, bits_per_symbol)),
        }
    }

    /// The per-symbol total complex AWGN noise variance (`N0 = 2 sigma^2`) the
    /// soft demapper must assume to be physically consistent with this channel.
    ///
    /// Computed in `f64` and rounded once, `N0 = (2 * sigma_sq) as f32` with
    /// `sigma_sq = 1 / (2 * 10^(Es/N0 / 10))`, matching
    /// [`DvbT2BicmFrameSim::noise_var`](crate::frame_sim::DvbT2BicmFrameSim::noise_var)
    /// bit for bit. Squaring the `f32` sigma the [`Awgn`] stage injects rounds
    /// twice and can differ by an ULP.
    ///
    /// May be non-finite or zero if `es_n0_db` is non-finite or so large that
    /// `sigma^2` underflows; [`Channel::validate`] rejects those cases.
    fn demap_noise_var(self) -> f32 {
        match self {
            Self::Awgn { es_n0_db } => crate::channels::es_n0_db_to_n0(es_n0_db),
        }
    }

    /// Validates this channel's parameters, returning the demapper `N0` it
    /// implies on success.
    ///
    /// The rejected inputs are those that panic the demap stages'
    /// `with_noise_var`.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::InvalidChannel`] (with a human-readable reason) when
    /// the Es/N0 is non-finite or the derived `N0` is non-finite or `<= 0`.
    fn validate(self) -> Result<f32, BuildError> {
        match self {
            Self::Awgn { es_n0_db } => {
                if !es_n0_db.0.is_finite() {
                    return Err(BuildError::InvalidChannel {
                        reason: format!("AWGN Es/N0 must be a finite number of dB, got {es_n0_db}"),
                    });
                }
                let n0 = self.demap_noise_var();
                if !n0.is_finite() || n0 <= 0.0 {
                    return Err(BuildError::InvalidChannel {
                        reason: format!(
                            "AWGN Es/N0 = {es_n0_db} dB yields a demapper noise variance \
                             N0 = {n0} that is not finite and strictly positive \
                             (Es/N0 too large, underflowing N0 to zero)"
                        ),
                    });
                }
                Ok(n0)
            }
        }
    }
}

macro_rules! run_setters {
    () => {
        fn config_mut(&mut self) -> &mut crate::PipelineConfig {
            &mut self
                .cfg_channel
                .as_mut()
                .expect("channel set before Ready")
                .1
        }

        /// Replaces the sweep points, in dB Es/N0, in simulation order.
        #[must_use]
        pub fn es_n0_points_db(mut self, points: impl Into<Vec<EsN0Db>>) -> Self {
            self.config_mut().es_n0_points_db = points.into();
            self
        }

        /// Sets the frame-error target per point. Zero disables early stopping.
        #[must_use]
        pub fn target_errors(mut self, target_errors: u64) -> Self {
            self.config_mut().target_errors = target_errors;
            self
        }

        /// Sets the maximum number of simulated frames per point.
        #[must_use]
        pub fn max_frames(mut self, max_frames: u64) -> Self {
            self.config_mut().max_frames = max_frames;
            self
        }

        /// Sets the number of parallel workers.
        #[must_use]
        pub fn parallelism(mut self, parallelism: std::num::NonZeroUsize) -> Self {
            self.config_mut().parallelism = parallelism;
            self
        }

        /// Sets the base seed for the ChaCha20 random streams.
        #[must_use]
        pub fn seed(mut self, seed: u64) -> Self {
            self.config_mut().seed = seed;
            self
        }

        /// Sets the optional per-SNR checkpoint directory.
        #[must_use]
        pub fn checkpoint_dir(mut self, checkpoint_dir: Option<std::path::PathBuf>) -> Self {
            self.config_mut().checkpoint_dir = checkpoint_dir;
            self
        }
    };
}

pub mod dvb_t2;
pub mod nr_5g;
