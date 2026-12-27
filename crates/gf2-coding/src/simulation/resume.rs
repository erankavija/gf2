use crate::checkpoint::ConfigHash;
use std::path::PathBuf;
#[cfg(feature = "sim-observability")]
use std::{io, path::Path};

/// A reason a simulation sweep could not complete.
#[derive(Debug)]
#[non_exhaustive]
pub enum SimulationError {
    /// The caller requested a stop. Configured checkpoints were flushed.
    Interrupted,
    /// The CSV header does not identify the query statistic unambiguously.
    IncompatibleCsv {
        /// CSV that cannot be reused.
        path: PathBuf,
    },
    /// A checkpoint directory or file could not be accessed.
    Io {
        /// Directory or file being accessed.
        path: PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// A marker or point cannot be decoded as a checkpoint.
    InvalidCheckpoint {
        /// File containing the invalid data.
        path: PathBuf,
        /// Underlying parse or validation failure.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A marker or point belongs to another configuration.
    ConfigHashMismatch {
        /// File containing the other identity.
        path: PathBuf,
        /// Identity read from the file.
        loaded: ConfigHash,
        /// Identity of the requested simulation.
        expected: ConfigHash,
    },
}

impl std::fmt::Display for SimulationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interrupted => f.write_str("simulation interrupted"),
            Self::IncompatibleCsv { path } => write!(
                f,
                "incompatible CSV header at {}: avg_queries_per_bit needs unambiguous \
                 decoder query counts. Choose a fresh output path or move the file away.",
                path.display()
            ),
            Self::Io { path, source } => {
                write!(f, "checkpoint I/O at {}: {source}", path.display())
            }
            Self::InvalidCheckpoint { path, source } => {
                write!(f, "invalid checkpoint at {}: {source}", path.display())
            }
            Self::ConfigHashMismatch {
                path,
                loaded,
                expected,
            } => write!(
                f,
                "checkpoint config hash mismatch at {}: stored {loaded}, expected {expected}",
                path.display(),
            ),
        }
    }
}

impl std::error::Error for SimulationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::InvalidCheckpoint { source, .. } => Some(source.as_ref()),
            Self::Interrupted | Self::IncompatibleCsv { .. } | Self::ConfigHashMismatch { .. } => {
                None
            }
        }
    }
}

#[cfg(feature = "sim-observability")]
pub(super) fn io_at(path: &Path) -> impl FnOnce(io::Error) -> SimulationError + '_ {
    |source| SimulationError::Io {
        path: path.to_owned(),
        source,
    }
}

#[cfg(feature = "sim-observability")]
mod preflight {
    use super::{io, io_at, ConfigHash, Path, SimulationError};
    use crate::simulation::{
        checkpoint_path, compute_config_hash, config_hash_path, SimulationConfig, SnrCheckpoint,
    };
    use std::{collections::HashMap, fs};

    fn check_hash(
        path: &Path,
        loaded: ConfigHash,
        expected: ConfigHash,
    ) -> Result<(), SimulationError> {
        if loaded != expected {
            return Err(SimulationError::ConfigHashMismatch {
                path: path.to_owned(),
                loaded,
                expected,
            });
        }
        Ok(())
    }

    fn read_if_present(path: &Path) -> Result<Option<String>, SimulationError> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            // A dangling symlink is an unreadable checkpoint, not a free slot.
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(e) => Err(io_at(path)(e)),
        }
    }

    fn decode_point(
        dir: &Path,
        path: &Path,
        text: &str,
        expected: ConfigHash,
    ) -> Result<SnrCheckpoint, SimulationError> {
        let point: SnrCheckpoint =
            serde_json::from_str(text).map_err(|source| SimulationError::InvalidCheckpoint {
                path: path.to_owned(),
                source: Box::new(source),
            })?;
        check_hash(path, point.config_hash, expected)?;
        if path != checkpoint_path(dir, point.snr_index) {
            return Err(SimulationError::InvalidCheckpoint {
                path: path.to_owned(),
                source: format!("unexpected SNR index {}", point.snr_index).into(),
            });
        }
        Ok(point)
    }

    impl SimulationConfig {
        /// Read each point once. No tracing, output or point work begins until
        /// every participating checkpoint has passed validation.
        pub(in crate::simulation) fn checkpoints(
            &self,
            seed: u64,
        ) -> Result<(ConfigHash, HashMap<usize, SnrCheckpoint>), SimulationError> {
            let hash = compute_config_hash(self, seed);
            let mut points = HashMap::new();
            let Some(dir) = self.checkpoint_dir.as_deref() else {
                return Ok((hash, points));
            };
            fs::create_dir_all(dir).map_err(io_at(dir))?;
            let marker = config_hash_path(dir);
            if let Some(text) = read_if_present(&marker)? {
                let stored = text.trim().parse::<ConfigHash>().map_err(|source| {
                    SimulationError::InvalidCheckpoint {
                        path: marker.clone(),
                        source: Box::new(source),
                    }
                })?;
                check_hash(&marker, stored, hash)?;
                for index in 0..self.eb_n0_points_db.len() {
                    let path = checkpoint_path(dir, index);
                    if let Some(text) = read_if_present(&path)? {
                        points.insert(index, decode_point(dir, &path, &text, hash)?);
                    }
                }
            } else {
                // A missing marker can be reconstructed only after checking
                // all surviving points, even those outside the requested list.
                for entry in fs::read_dir(dir).map_err(io_at(dir))? {
                    let path = entry.map_err(io_at(dir))?.path();
                    if path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("snr_") && n.ends_with(".json"))
                    {
                        let text = fs::read_to_string(&path).map_err(io_at(&path))?;
                        let point = decode_point(dir, &path, &text, hash)?;
                        points.insert(point.snr_index, point);
                    }
                }
                fs::write(&marker, hash.to_string()).map_err(io_at(&marker))?;
            }
            Ok((hash, points))
        }
    }
}
