use super::LinkIdentity;
use crate::checkpoint::ConfigHash;
#[cfg(feature = "sim-observability")]
use std::io;
use std::path::{Path, PathBuf};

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
    /// Resuming needs [`SimulationConfig::link`](super::SimulationConfig::link),
    /// which the configuration does not have.
    MissingIdentity {
        /// CSV with rows, or checkpoint directory.
        path: PathBuf,
    },
    /// [`SimulationConfig::link`](super::SimulationConfig::link) names another
    /// link than the one that the entry point simulates.
    WrongLink {
        /// Link of the configuration.
        given: Box<LinkIdentity>,
        /// Link that the entry point simulates.
        actual: Box<LinkIdentity>,
    },
    /// Stored results belong to another code, channel, decoder or iteration
    /// cap, or do not record theirs. The message names each difference.
    IdentityMismatch {
        /// File with the stored results.
        path: PathBuf,
        /// Identity read from the file, if it records one.
        stored: Option<Box<LinkIdentity>>,
        /// Identity of the requested simulation.
        requested: Box<LinkIdentity>,
    },
    /// A marker or point has the requested link and another seed, point list,
    /// stopping criterion or random-stream scheme.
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
            Self::WrongLink { given, actual } => write!(
                f,
                "SimulationConfig::link is {given}, and this entry point simulates {actual}. \
                 Leave the link unset."
            ),
            Self::MissingIdentity { path } => write!(
                f,
                "cannot resume from {}: the configuration does not identify its code, channel \
                 and decoder. Set SimulationConfig::link.",
                path.display()
            ),
            Self::IdentityMismatch {
                path,
                stored,
                requested,
            } => {
                write!(f, "cannot resume from {}: ", path.display())?;
                match stored {
                    Some(stored) => {
                        f.write_str("its results belong to another simulation.")?;
                        stored.write_differences(requested, f)?;
                    }
                    None => write!(
                        f,
                        "it does not record the code, channel and decoder of its results.\n  \
                         requested: {requested}"
                    )?,
                }
                f.write_str(
                    "\nThe file is unchanged. Resume with the configuration that produced it, \
                     or choose a fresh path.",
                )
            }
            Self::ConfigHashMismatch {
                path,
                loaded,
                expected,
            } => write!(
                f,
                "checkpoint config hash mismatch at {}: stored {loaded}, expected {expected}. \
                 The seed, the points, a stopping criterion or the random-stream scheme differs.",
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
            Self::Interrupted
            | Self::IncompatibleCsv { .. }
            | Self::MissingIdentity { .. }
            | Self::WrongLink { .. }
            | Self::IdentityMismatch { .. }
            | Self::ConfigHashMismatch { .. } => None,
        }
    }
}

/// Accepts results at `path` that record `stored` for a sweep of `requested`.
pub(super) fn check_link(
    path: &Path,
    stored: Option<&LinkIdentity>,
    requested: Option<&LinkIdentity>,
) -> Result<(), SimulationError> {
    let Some(requested) = requested else {
        return Err(SimulationError::MissingIdentity {
            path: path.to_owned(),
        });
    };
    if stored != Some(requested) {
        return Err(SimulationError::IdentityMismatch {
            path: path.to_owned(),
            stored: stored.cloned().map(Box::new),
            requested: Box::new(requested.clone()),
        });
    }
    Ok(())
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
    use super::{check_link, io, io_at, ConfigHash, LinkIdentity, Path, SimulationError};
    use crate::simulation::{
        checkpoint_path, compute_config_hash, config_hash_path, SimulationConfig, SnrCheckpoint,
    };
    use std::{collections::HashMap, fs};

    /// The configuration that the files of a checkpoint directory belong to.
    struct Expected<'a> {
        hash: ConfigHash,
        link: &'a LinkIdentity,
    }

    impl Expected<'_> {
        /// Checks what the file at `path` records. The link comes first,
        /// since its error names the difference and the hash also covers it.
        fn check(
            &self,
            path: &Path,
            loaded: ConfigHash,
            link: Option<&LinkIdentity>,
        ) -> Result<(), SimulationError> {
            check_link(path, link, Some(self.link))?;
            check_hash(path, loaded, self.hash)
        }

        fn marker(&self) -> String {
            format!("{}\n{}\n", self.hash, self.link)
        }

        fn check_marker(&self, path: &Path, text: &str) -> Result<(), SimulationError> {
            let invalid = |source| SimulationError::InvalidCheckpoint {
                path: path.to_owned(),
                source,
            };
            let mut lines = text.lines();
            let hash = lines.next().unwrap_or_default().trim();
            let hash = hash
                .parse::<ConfigHash>()
                .map_err(|e| invalid(Box::new(e)))?;
            let link = lines
                .next()
                .map(str::parse::<LinkIdentity>)
                .transpose()
                .map_err(|e| invalid(Box::new(e)))?;
            self.check(path, hash, link.as_ref())
        }
    }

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
        expected: &Expected<'_>,
    ) -> Result<SnrCheckpoint, SimulationError> {
        let point: SnrCheckpoint =
            serde_json::from_str(text).map_err(|source| SimulationError::InvalidCheckpoint {
                path: path.to_owned(),
                source: Box::new(source),
            })?;
        expected.check(path, point.config_hash, point.link.as_ref())?;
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
        ///
        /// Each file must record this configuration's
        /// [`link`](Self::link) with the iteration cap and the hash of
        /// [`compute_config_hash`], which covers nothing about the code,
        /// channel and decoder beyond the link.
        pub(in crate::simulation) fn checkpoints(
            &self,
            seed: u64,
        ) -> Result<(ConfigHash, HashMap<usize, SnrCheckpoint>), SimulationError> {
            let hash = compute_config_hash(self, seed);
            let mut points = HashMap::new();
            let Some(dir) = self.checkpoint_dir.as_deref() else {
                return Ok((hash, points));
            };
            let recorded = self.recorded_link();
            let Some(link) = recorded.as_ref() else {
                return Err(SimulationError::MissingIdentity {
                    path: dir.to_owned(),
                });
            };
            let expected = Expected { hash, link };
            fs::create_dir_all(dir).map_err(io_at(dir))?;
            let marker = config_hash_path(dir);
            if let Some(text) = read_if_present(&marker)? {
                expected.check_marker(&marker, &text)?;
                for index in 0..self.eb_n0_points_db.len() {
                    let path = checkpoint_path(dir, index);
                    if let Some(text) = read_if_present(&path)? {
                        points.insert(index, decode_point(dir, &path, &text, &expected)?);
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
                        let point = decode_point(dir, &path, &text, &expected)?;
                        points.insert(point.snr_index, point);
                    }
                }
                fs::write(&marker, expected.marker()).map_err(io_at(&marker))?;
            }
            Ok((hash, points))
        }
    }
}
