//! Error type hierarchy for the simulation pipeline.

use std::path::PathBuf;

use crate::checkpoint::ConfigHash;
use crate::graph::StageId;
use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::simulation::LinkIdentity;
#[cfg(feature = "hip")]
use gf2_kernels_hip::host::DeviceId;

/// The top-level error returned by [`Stage::process`](crate::Stage::process)
/// and the pipeline run entry points.
///
/// Splits into a [`RecoverableError`] (the executor may substitute a CPU
/// fallback and continue) and a [`FatalError`] (the run aborts).
#[derive(Debug)]
pub enum StageError {
    /// A recoverable error; the executor may retry on a CPU fallback.
    Recoverable(RecoverableError),
    /// A fatal error; the run aborts.
    Fatal(FatalError),
    /// A type-erased batch or scratch could not be downcast to the concrete
    /// type the stage expects.
    ///
    /// Raised by [`AnyStage::process_any`](crate::AnyStage::process_any) when
    /// the runtime batch type does not match the stage's compile-time input
    /// type, or when the supplied scratch does not match the stage's
    /// `Scratch` type.
    TypeMismatch {
        /// The [`TypeId`](std::any::TypeId) the stage expected.
        expected: std::any::TypeId,
        /// The [`TypeId`](std::any::TypeId) actually supplied, if it could be
        /// determined.
        actual: std::any::TypeId,
    },
}

/// An error the executor may recover from by substituting a CPU fallback.
#[derive(Debug)]
#[non_exhaustive]
pub enum RecoverableError {
    /// A GPU allocation failed.
    ///
    /// The executor substitutes the stage's CPU fallback on the offending
    /// batch and continues. Promoted to
    /// [`FatalError::OutOfMemory`] when `--strict-gpu` is set.
    #[cfg(feature = "hip")]
    OutOfMemory {
        /// The HIP device that ran out of memory.
        device_id: DeviceId,
        /// The allocation size, in bytes, that failed.
        bytes_requested: usize,
    },
    /// A transient error wrapping an arbitrary underlying cause.
    Transient(Box<dyn std::error::Error + Send + Sync>),
}

/// An unrecoverable error that aborts the run.
#[derive(Debug)]
#[non_exhaustive]
pub enum FatalError {
    /// A GPU allocation failed and no recovery is permitted.
    ///
    /// Promoted from [`RecoverableError::OutOfMemory`] when `--strict-gpu` is
    /// set, or raised unconditionally when a CPU fallback is also OOM.
    #[cfg(feature = "hip")]
    OutOfMemory {
        /// The HIP device that ran out of memory.
        device_id: DeviceId,
        /// The allocation size, in bytes, that failed.
        bytes_requested: usize,
    },
    /// A GPU kernel launch failed.
    KernelLaunch {
        /// The HIP error code returned by the launch.
        hip_code: i32,
        /// The kernel name.
        kernel: &'static str,
        /// A rendering of the launch arguments for diagnostics.
        args: String,
    },
    /// No usable GPU device was found at pipeline construction.
    DeviceUnavailable,
    /// A [`BuildError`], raised when a pipeline is built, run or resumed.
    BuildError(BuildError),
    /// A recoverable error was retried on a CPU fallback that also failed.
    CpuFallbackAlsoFailed {
        /// The original recoverable error that triggered the fallback.
        original: Box<RecoverableError>,
    },
}

/// An error in the construction of a pipeline, in the validation a run applies
/// to it, or in the checkpoint a run resumes from.
#[derive(Debug)]
pub enum BuildError {
    /// The stage graph contains a cycle.
    Cyclic {
        /// The stages involved in the cycle.
        involved: Vec<StageId>,
    },
    /// A connection joins a producer and consumer with incompatible types.
    TypeMismatch {
        /// The producing stage.
        from_stage: StageId,
        /// The producer's output element type.
        from_type: std::any::TypeId,
        /// The consuming stage.
        to_stage: StageId,
        /// The consumer's expected input element type.
        to_type: std::any::TypeId,
    },
    /// The stage graph is not one weakly connected component.
    Disconnected {
        /// The stages outside the component of the first added stage.
        stages: Vec<StageId>,
    },
    /// A connection names a stage id that refers to no added stage.
    UnknownStage {
        /// The unknown id.
        stage: StageId,
    },
    /// A run entry point received a pipeline without a
    /// [`RunPlan`](crate::executor::RunPlan), which the
    /// [`presets`](crate::presets) attach.
    MissingRunPlan,
    /// A GPU-only stage has no CPU fallback.
    NoFallback {
        /// The offending GPU stage.
        gpu_stage: StageId,
    },
    /// An invalid `(rate, modulation)` combination was requested.
    ///
    /// The descriptors are strings so that every preset reports the values
    /// it rejects without mapping them onto a shared enum.
    InvalidModcod {
        /// A human-readable rendering of the requested code rate (e.g.
        /// `"5/6"`).
        rate: String,
        /// A human-readable rendering of the requested modulation (e.g.
        /// `"QPSK"`).
        modulation: String,
    },
    /// A stage does not implement a modulation.
    UnsupportedModulation {
        /// The refused modulation.
        modulation: DvbT2Modulation,
    },
    /// The operating system refused a worker thread.
    WorkerPool {
        /// Number of worker threads requested.
        threads: usize,
        /// The failure of the thread pool.
        source: rayon::ThreadPoolBuildError,
    },
    /// An invalid 5G NR LDPC builder parameter combination was requested
    /// (`@/citation/ThreeGpp2017`).
    ///
    /// Raised by the constructors of the Gray-QAM stages of
    /// [`stages::nr_5g`](crate::stages::nr_5g) for a modulation order without a
    /// constellation, and by the [`Pipeline::nr_5g`](crate::Pipeline::nr_5g) preset's
    /// `build()` for every parameter rejection other than a channel fault,
    /// for example a lifting size `Z` outside Table 5.3.2-1 or a modulation
    /// order whose bits-per-symbol does not divide the rate-matched length
    /// `E` (`@/citation/ThreeGpp2020` §5.4.2.2).
    InvalidNr5gParams {
        /// A human-readable explanation of the rejected parameter combination.
        reason: String,
    },
    /// A channel parameter is invalid — e.g. a non-finite (`NaN`/`±inf`) Es/N0,
    /// or one so large that the derived demapper noise variance underflows to a
    /// non-positive value.
    ///
    /// Returned by a preset's `build()`.
    InvalidChannel {
        /// A human-readable explanation of the rejected channel parameter.
        reason: String,
    },
    /// A pipeline, its configuration or the state of its run failed a
    /// validation that has no dedicated variant.
    ///
    /// Raised by a preset's `build()` and, as
    /// `StageError::Fatal(FatalError::BuildError(..))`, by the run entry
    /// points.
    ExecutionValidation {
        /// A human-readable explanation of the inconsistency found.
        reason: String,
    },
    /// A loaded checkpoint was written in another checkpoint format. The format
    /// fixes the random streams of the frames, so the resume aborts.
    CheckpointFormatMismatch {
        /// The format recorded in the loaded checkpoint.
        loaded: String,
        /// The format this version reads.
        expected: String,
    },
    /// A checkpoint file exists and cannot be read.
    CheckpointUnreadable {
        /// The checkpoint file.
        path: PathBuf,
        /// The read failure.
        source: std::io::Error,
    },
    /// A checkpoint file holds no valid checkpoint.
    CheckpointInvalid {
        /// The checkpoint file.
        path: PathBuf,
        /// What the file's content violates.
        source: serde_json::Error,
    },
    /// A pipeline built from a caller's own stages states no link, so it has no
    /// checkpoints. [`Chain::with_link`](crate::graph::Chain::with_link) states
    /// one.
    MissingLink,
    /// A loaded checkpoint records another code, channel or decoder than the
    /// live run, or none; the resume aborts.
    LinkMismatch {
        /// The checkpoint file.
        path: PathBuf,
        /// The link recorded in the loaded checkpoint, if any.
        loaded: Option<Box<LinkIdentity>>,
        /// The link of the live run.
        expected: Box<LinkIdentity>,
    },
    /// A loaded checkpoint's `config_hash` does not match the identity of the
    /// live run ([`pipeline_config_hash`](crate::snr_checkpoint::pipeline_config_hash)
    /// for a [`Pipeline`](crate::Pipeline) sweep); the resume aborts.
    ConfigHashMismatch {
        /// The hash recorded in the loaded checkpoint.
        loaded: ConfigHash,
        /// The hash of the live configuration.
        expected: ConfigHash,
    },
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cyclic { involved } => write!(f, "cycle involving stages {involved:?}"),
            Self::TypeMismatch { from_stage, from_type, to_stage, to_type } => write!(
                f,
                "incompatible types on edge {from_stage:?} → {to_stage:?}: {from_type:?} → {to_type:?}"
            ),
            Self::Disconnected { stages } => write!(f, "disconnected stages: {stages:?}"),
            Self::UnknownStage { stage } => write!(f, "unknown stage {stage:?}"),
            Self::MissingLink => f.write_str(
                "the pipeline names no code, channel and decoder, so a checkpoint could not tell \
                 whose frames it holds. State them with Chain::with_link",
            ),
            Self::MissingRunPlan => write!(f, "the pipeline carries no run plan"),
            Self::NoFallback { gpu_stage: stage } => write!(f, "GPU stage {stage:?} has no CPU fallback"),
            Self::InvalidModcod { rate, modulation } => write!(f, "unsupported MODCOD: rate {rate}, {modulation}"),
            Self::UnsupportedModulation { modulation } => write!(f, "unsupported modulation {modulation:?}"),
            Self::WorkerPool { threads, source } => write!(f, "cannot start {threads} worker threads: {source}"),
            Self::InvalidNr5gParams { reason } => write!(f, "invalid 5G NR parameters: {reason}"),
            Self::InvalidChannel { reason } => write!(f, "invalid channel: {reason}"),
            Self::ExecutionValidation { reason } => write!(f, "invalid pipeline execution: {reason}"),
            Self::CheckpointFormatMismatch { loaded, expected } => write!(
                f,
                "the checkpoint has {loaded} and this version reads {expected}: frames of another \
                 checkpoint format may come from other random streams, so the sweep cannot be \
                 continued. Run it from the start in a new checkpoint directory"
            ),
            Self::CheckpointUnreadable { path, source } => write!(f, "cannot read checkpoint {}: {source}", path.display()),
            Self::CheckpointInvalid { path, source } => write!(f, "invalid checkpoint {}: {source}", path.display()),
            Self::LinkMismatch { path, loaded: Some(loaded), expected } => {
                write!(f, "checkpoint {} belongs to another simulation.", path.display())?;
                loaded.write_differences(expected, f)?;
                f.write_str(
                    "\nThe file is unchanged. Resume with the configuration that produced it, or \
                     choose a fresh checkpoint directory.",
                )
            }
            Self::LinkMismatch { path, loaded: None, expected } => write!(
                f,
                "checkpoint {} records no link, so its code, channel and decoder are unknown.\n  \
                 requested: {expected}\nThe file is unchanged. Choose a fresh checkpoint directory.",
                path.display()
            ),
            Self::ConfigHashMismatch { loaded, expected } => write!(f, "checkpoint configuration hash {loaded} does not match {expected}"),
        }
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::WorkerPool { source, .. } => Some(source),
            Self::CheckpointUnreadable { source, .. } => Some(source),
            Self::CheckpointInvalid { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<BuildError> for StageError {
    fn from(error: BuildError) -> Self {
        Self::Fatal(FatalError::BuildError(error))
    }
}

impl std::fmt::Display for RecoverableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "hip")]
            Self::OutOfMemory {
                device_id,
                bytes_requested,
            } => write!(
                f,
                "device {device_id} could not allocate {bytes_requested} bytes"
            ),
            Self::Transient(cause) => write!(f, "transient error: {cause}"),
        }
    }
}

impl std::error::Error for RecoverableError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(feature = "hip")]
            Self::OutOfMemory { .. } => None,
            Self::Transient(cause) => Some(cause.as_ref()),
        }
    }
}

impl std::fmt::Display for FatalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "hip")]
            Self::OutOfMemory {
                device_id,
                bytes_requested,
            } => write!(
                f,
                "device {device_id} could not allocate {bytes_requested} bytes"
            ),
            Self::KernelLaunch {
                hip_code,
                kernel,
                args,
            } => write!(
                f,
                "launch of kernel {kernel} failed with HIP code {hip_code} ({args})"
            ),
            Self::DeviceUnavailable => f.write_str("no usable GPU device"),
            Self::BuildError(error) => error.fmt(f),
            Self::CpuFallbackAlsoFailed { original } => {
                write!(f, "the CPU fallback also failed after: {original}")
            }
        }
    }
}

impl std::error::Error for FatalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            // `Display` is that of the `BuildError`, so the chain skips it.
            Self::BuildError(error) => std::error::Error::source(error),
            Self::CpuFallbackAlsoFailed { original } => Some(original.as_ref()),
            _ => None,
        }
    }
}

impl std::fmt::Display for StageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StageError::Recoverable(e) => write!(f, "recoverable stage error: {e}"),
            StageError::Fatal(e) => write!(f, "fatal stage error: {e}"),
            StageError::TypeMismatch { expected, actual } => write!(
                f,
                "type-erased downcast failed: expected {expected:?}, got {actual:?}"
            ),
        }
    }
}

impl std::error::Error for StageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Recoverable(error) => Some(error),
            Self::Fatal(error) => Some(error),
            Self::TypeMismatch { .. } => None,
        }
    }
}

/// A fatal [`BuildError::ExecutionValidation`].
pub(crate) fn exec_err(reason: impl Into<String>) -> StageError {
    BuildError::ExecutionValidation {
        reason: reason.into(),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::TypeId;

    #[test]
    fn a_refused_worker_thread_is_the_source_of_the_build_error() {
        let source = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .spawn_handler(|_| Err(std::io::Error::other("thread limit")))
            .build()
            .err()
            .unwrap();
        let error = BuildError::WorkerPool { threads: 1, source };
        let source = std::error::Error::source(&error).unwrap();
        assert!(source.to_string().contains("thread limit"));
        assert!(error.to_string().contains("thread limit"));
    }

    #[test]
    fn test_stage_error_display_recoverable() {
        let r = StageError::Recoverable(RecoverableError::Transient("link reset".into()));
        let s = format!("{r}");
        assert!(s.contains("recoverable"), "Recoverable variant: {s}");
    }

    #[test]
    fn test_stage_error_display_fatal() {
        let f = StageError::Fatal(FatalError::KernelLaunch {
            hip_code: 42,
            kernel: "test_kernel",
            args: "args".to_string(),
        });
        let s = format!("{f}");
        assert!(s.contains("fatal"), "Fatal variant: {s}");
    }

    #[test]
    fn test_stage_error_display_type_mismatch() {
        let tm = StageError::TypeMismatch {
            expected: TypeId::of::<u32>(),
            actual: TypeId::of::<u64>(),
        };
        let s = format!("{tm}");
        assert!(s.contains("downcast"), "TypeMismatch variant: {s}");
    }

    #[test]
    fn test_stage_error_is_error_trait() {
        let e: &dyn std::error::Error = &StageError::Fatal(FatalError::DeviceUnavailable);
        assert!(!format!("{e}").is_empty());
    }

    /// Each layer of a failed run is reachable through `source`.
    #[test]
    fn stage_error_sources_reach_the_innermost_error() {
        use std::error::Error as _;

        let error = StageError::Fatal(FatalError::CpuFallbackAlsoFailed {
            original: Box::new(RecoverableError::Transient("link reset".into())),
        });

        let fatal = error.source().expect("the fatal error");
        let recoverable = fatal.source().expect("the recoverable error");
        let cause = recoverable.source().expect("the wrapped cause");
        assert_eq!(cause.to_string(), "link reset");
        assert!(error.to_string().contains("link reset"), "{error}");
    }
}
