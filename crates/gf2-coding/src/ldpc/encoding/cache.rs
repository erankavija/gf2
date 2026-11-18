//! Opt-in cache of preprocessed LDPC encoding matrices.
//!
//! The v2 format names each pair `v2_n{n}_k{k}_h{fingerprint}` using the
//! complete parity-check fingerprint in hexadecimal. The `.gf2` file holds the
//! parity part. The `.cols` file lists the message and parity columns, one line
//! each.
//!
//! The v1 migration reads unversioned `n{n}_k{k}_h{partial}`
//! pairs when their column file contains the complete identity on its third
//! line. Lookups use that identity. Unstamped entries and duplicate v1
//! candidates for the same identity are cache misses. A v2 pair takes
//! precedence, and saving writes v2 pairs. The v1 reader's removal is tracked
//! by @/issue/f1a2b794 once maintained directories use v2.

use super::{parity_check_fingerprint, PreprocessError, RuEncodingMatrices};
use crate::{CodeFingerprint, LdpcCode};
use gf2_core::io::IoError;
use gf2_core::{sparse::SpBitMatrixDual, BitMatrix};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Errors that can occur during cache I/O operations.
#[derive(Debug)]
pub enum CacheIoError {
    /// Standard I/O error (file not found, permissions, etc.)
    IoError(io::Error),
    /// GF(2) serialization error
    Gf2IoError(IoError),
}

impl std::fmt::Display for CacheIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IoError(e) => write!(f, "I/O error: {}", e),
            Self::Gf2IoError(e) => write!(f, "GF(2) serialization error: {}", e),
        }
    }
}

impl std::error::Error for CacheIoError {}

/// The complete identity of a binary LDPC parity-check matrix and its cache file dimensions.
#[derive(Debug, Clone, Hash, Eq, PartialEq)]
pub struct CacheKey {
    n: usize,
    k: usize,
    fingerprint: CodeFingerprint,
}

impl CacheKey {
    /// Builds the key by fingerprinting every parity-check row in O(m + nnz).
    #[must_use]
    pub fn from_matrix(h: &SpBitMatrixDual) -> Self {
        Self {
            n: h.cols(),
            k: h.cols().saturating_sub(h.rows()),
            fingerprint: parity_check_fingerprint(h),
        }
    }

    /// Returns the key of an LDPC code in constant time.
    #[must_use]
    pub fn from_code(code: &LdpcCode) -> Self {
        Self {
            n: code.n(),
            k: code.k(),
            fingerprint: code.fingerprint(),
        }
    }

    /// Returns the v2 files of this key's entry in `dir`.
    #[must_use]
    pub fn entry_files(&self, dir: &Path) -> CacheEntryFiles {
        let stem = dir.join(format!(
            "{V2_PREFIX}n{}_k{}_h{:016x}",
            self.n, self.k, self.fingerprint
        ));
        CacheEntryFiles {
            parity: stem.with_extension(PARITY_EXTENSION),
            columns: stem.with_extension(COLUMNS_EXTENSION),
        }
    }
}

const V2_PREFIX: &str = "v2_";
const PARITY_EXTENSION: &str = "gf2";
const COLUMNS_EXTENSION: &str = "cols";

/// The files one [`EncodingCache`] entry occupies in a cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntryFiles {
    /// The k × (n − k) parity part, in the binary `BitMatrix` format.
    pub parity: PathBuf,
    /// The message columns and then the parity columns, as two lines of
    /// space-separated decimal indices.
    pub columns: PathBuf,
}

/// Thread-safe cache of preprocessed LDPC encoding matrices keyed by the
/// complete parity-check identity.
#[derive(Default)]
pub struct EncodingCache {
    cache: RwLock<HashMap<CacheKey, Arc<RuEncodingMatrices>>>,
}

impl EncodingCache {
    /// Creates an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks up matrices by their complete identity without preprocessing.
    pub fn get(&self, key: &CacheKey) -> Option<Arc<RuEncodingMatrices>> {
        self.cache.read().unwrap().get(key).cloned()
    }

    /// Returns the cached matrices for `h`, preprocessing it on a miss.
    /// The lookup fingerprints `h` in O(m + nnz).
    ///
    /// # Errors
    ///
    /// Returns [`PreprocessError`] if preprocessing fails.
    pub fn get_or_compute(
        &self,
        h: &SpBitMatrixDual,
    ) -> Result<Arc<RuEncodingMatrices>, PreprocessError> {
        self.get_or_compute_keyed(CacheKey::from_matrix(h), h)
    }

    pub(crate) fn get_or_compute_for_code(
        &self,
        code: &LdpcCode,
    ) -> Result<Arc<RuEncodingMatrices>, PreprocessError> {
        self.get_or_compute_keyed(CacheKey::from_code(code), code.parity_check_matrix())
    }

    fn get_or_compute_keyed(
        &self,
        key: CacheKey,
        h: &SpBitMatrixDual,
    ) -> Result<Arc<RuEncodingMatrices>, PreprocessError> {
        if let Some(matrices) = self.get(&key) {
            return Ok(matrices);
        }
        let matrices = Arc::new(RuEncodingMatrices::preprocess(h)?);
        Ok(Arc::clone(
            self.cache.write().unwrap().entry(key).or_insert(matrices),
        ))
    }

    /// Preprocesses the encoding matrices of every DVB-T2 frame size and code
    /// rate into the cache.
    pub fn precompute_dvb_t2(&self) {
        use crate::bch::CodeRate;
        use crate::ldpc::dvb_t2::FrameSize;

        let configs = [
            (FrameSize::Short, CodeRate::Rate1_2),
            (FrameSize::Short, CodeRate::Rate3_5),
            (FrameSize::Short, CodeRate::Rate2_3),
            (FrameSize::Short, CodeRate::Rate3_4),
            (FrameSize::Short, CodeRate::Rate4_5),
            (FrameSize::Short, CodeRate::Rate5_6),
            (FrameSize::Normal, CodeRate::Rate1_2),
            (FrameSize::Normal, CodeRate::Rate3_5),
            (FrameSize::Normal, CodeRate::Rate2_3),
            (FrameSize::Normal, CodeRate::Rate3_4),
            (FrameSize::Normal, CodeRate::Rate4_5),
            (FrameSize::Normal, CodeRate::Rate5_6),
        ];

        eprintln!("Preprocessing all DVB-T2 LDPC configurations...");
        let total_start = std::time::Instant::now();

        for (i, (frame_size, rate)) in configs.iter().enumerate() {
            eprint!("[{:2}/12] {:?} {:?}... ", i + 1, frame_size, rate);
            let start = std::time::Instant::now();

            let code = match frame_size {
                FrameSize::Short => LdpcCode::dvb_t2_short(*rate),
                FrameSize::Normal => LdpcCode::dvb_t2_normal(*rate),
            };

            let _ = self.get_or_compute_for_code(&code);

            let elapsed = start.elapsed();
            eprintln!("done in {:.1}s", elapsed.as_secs_f64());
        }

        let total_elapsed = total_start.elapsed();
        eprintln!(
            "\nAll configurations preprocessed in {:.1}s",
            total_elapsed.as_secs_f64()
        );
    }

    /// Get cache statistics.
    pub fn stats(&self) -> CacheStats {
        let cache_read = self.cache.read().unwrap();
        CacheStats {
            entries: cache_read.len(),
        }
    }

    /// Clear all cached entries.
    pub fn clear(&self) {
        let mut cache_write = self.cache.write().unwrap();
        cache_write.clear();
    }

    /// Saves each entry to the directory `path` (created if missing) as the
    /// files [`CacheKey::entry_files`] names.
    ///
    /// # Errors
    ///
    /// Returns error if directory creation or file writing fails.
    pub fn save_to_directory(&self, path: &Path) -> Result<(), CacheIoError> {
        std::fs::create_dir_all(path).map_err(CacheIoError::IoError)?;

        let cache_read = self.cache.read().unwrap();

        for (key, matrices) in cache_read.iter() {
            let files = key.entry_files(path);
            matrices
                .parity_part()
                .save_to_file(&files.parity)
                .map_err(CacheIoError::Gf2IoError)?;
            std::fs::write(
                &files.columns,
                format_columns(matrices.systematic_cols(), matrices.parity_cols()),
            )
            .map_err(CacheIoError::IoError)?;
        }

        Ok(())
    }

    /// Loads complete entry pairs from `path`. An absent column file is a
    /// cache miss. Stamped, unambiguous v1 pairs can satisfy lookups by their
    /// complete identity and are saved in the v2 format.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory or a recognized pair cannot be read,
    /// or if a complete v2 pair contains invalid data.
    pub fn from_directory(path: &Path) -> Result<Self, CacheIoError> {
        let entries = std::fs::read_dir(path).map_err(CacheIoError::IoError)?;
        let mut current = HashMap::new();
        let mut legacy = cache_v1::Candidates::default();

        for entry in entries {
            let filepath = entry.map_err(CacheIoError::IoError)?.path();
            if filepath.extension().and_then(|s| s.to_str()) != Some(PARITY_EXTENSION) {
                continue;
            }
            let Some(stem) = filepath.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some((n, k, fingerprint)) = parse_filename(stem) else {
                continue;
            };
            let columns = match std::fs::read_to_string(filepath.with_extension(COLUMNS_EXTENSION))
            {
                Ok(text) => text,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(CacheIoError::IoError(error)),
            };
            let mut lines = columns.lines();
            let invalid = || {
                CacheIoError::IoError(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid cache entry {stem}"),
                ))
            };
            let Some((systematic_cols, parity_cols)) = parse_columns(&mut lines, n, k) else {
                if fingerprint.is_some() {
                    return Err(invalid());
                }
                continue;
            };
            let is_v2 = fingerprint.is_some();
            let fingerprint = if let Some(fingerprint) = fingerprint {
                if lines.next().is_some() {
                    return Err(invalid());
                }
                fingerprint
            } else {
                let Some(fingerprint) = cache_v1::complete_fingerprint(lines) else {
                    continue;
                };
                fingerprint
            };
            let parity_matrix =
                BitMatrix::load_from_file(&filepath).map_err(CacheIoError::Gf2IoError)?;
            if (parity_matrix.rows(), parity_matrix.cols()) != (k, n - k) {
                if is_v2 {
                    return Err(invalid());
                }
                continue;
            }
            let key = CacheKey { n, k, fingerprint };
            let matrices = Arc::new(RuEncodingMatrices::from_components(
                k,
                n,
                parity_matrix,
                systematic_cols,
                parity_cols,
            ));
            if is_v2 {
                current.insert(key, matrices);
            } else {
                legacy.insert(key, matrices);
            }
        }

        legacy.merge_into(&mut current);
        Ok(Self {
            cache: RwLock::new(current),
        })
    }

    /// Runs [`Self::precompute_dvb_t2`] on a fresh cache and saves it to
    /// `output_dir` (created if missing) for [`Self::from_directory`].
    ///
    /// # Errors
    ///
    /// Returns error if file writing fails.
    pub fn precompute_and_save_dvb_t2(output_dir: &Path) -> Result<(), CacheIoError> {
        let cache = Self::new();
        cache.precompute_dvb_t2();
        cache.save_to_directory(output_dir)?;
        Ok(())
    }
}

/// Cache statistics.
#[derive(Debug, Clone)]
pub struct CacheStats {
    /// Number of cached entries
    pub entries: usize,
}

fn format_columns(systematic: &[usize], parity: &[usize]) -> String {
    let line = |columns: &[usize]| {
        columns
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!("{}\n{}\n", line(systematic), line(parity))
}

fn parse_columns(
    lines: &mut std::str::Lines<'_>,
    n: usize,
    k: usize,
) -> Option<(Vec<usize>, Vec<usize>)> {
    let mut column_line = || -> Option<Vec<usize>> {
        lines
            .next()?
            .split_whitespace()
            .map(|word| word.parse().ok())
            .collect()
    };
    let (systematic, parity) = (column_line()?, column_line()?);
    if systematic.len() != k || parity.len() != n - k {
        return None;
    }
    let mut seen = vec![false; n];
    for &column in systematic.iter().chain(&parity) {
        if column >= n || std::mem::replace(&mut seen[column], true) {
            return None;
        }
    }
    Some((systematic, parity))
}

/// The optional fingerprint is present for v2, whose key is in its filename.
fn parse_filename(stem: &str) -> Option<(usize, usize, Option<CodeFingerprint>)> {
    if let Some(stem) = stem.strip_prefix(V2_PREFIX) {
        let (n, k, hash) = split_stem(stem)?;
        let fingerprint = CodeFingerprint::from_hex(hash)?;
        if stem == format!("n{n}_k{k}_h{fingerprint:016x}") {
            return Some((n, k, Some(fingerprint)));
        }
        return None;
    }
    let (n, k) = cache_v1::dimensions(stem)?;
    Some((n, k, None))
}

fn split_stem(stem: &str) -> Option<(usize, usize, &str)> {
    let (n, rest) = stem.strip_prefix('n')?.split_once("_k")?;
    let (k, hash) = rest.split_once("_h")?;
    let (n, k) = (n.parse().ok()?, k.parse().ok()?);
    (k <= n).then_some((n, k, hash))
}

// Cache format v1. Retire once maintained cache directories use v2 (@/issue/f1a2b794).
mod cache_v1 {
    use super::*;

    pub(super) fn dimensions(stem: &str) -> Option<(usize, usize)> {
        let (n, k, partial) = split_stem(stem)?;
        // The historical filename hash varies by toolchain. The third line
        // of the column file is the complete source identity.
        (!partial.is_empty()
            && partial.len() <= 16
            && partial.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some((n, k))
    }

    pub(super) fn complete_fingerprint(mut lines: std::str::Lines<'_>) -> Option<CodeFingerprint> {
        let fingerprint = CodeFingerprint::from_hex(lines.next()?.trim())?;
        lines.next().is_none().then_some(fingerprint)
    }

    #[derive(Default)]
    pub(super) struct Candidates(HashMap<CacheKey, Option<Arc<RuEncodingMatrices>>>);

    impl Candidates {
        pub(super) fn insert(&mut self, key: CacheKey, matrices: Arc<RuEncodingMatrices>) {
            self.0
                .entry(key)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(matrices));
        }

        pub(super) fn merge_into(self, current: &mut HashMap<CacheKey, Arc<RuEncodingMatrices>>) {
            for (key, matrices) in self.0 {
                if let Some(matrices) = matrices {
                    current.entry(key).or_insert(matrices);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::sparse::SpBitMatrixDual;

    fn simple_hamming_h() -> SpBitMatrixDual {
        let edges = vec![
            (0, 0),
            (0, 2),
            (0, 3),
            (0, 4),
            (1, 1),
            (1, 3),
            (1, 5),
            (2, 2),
            (2, 3),
            (2, 6),
        ];
        SpBitMatrixDual::from_coo(3, 7, &edges)
    }

    #[test]
    fn test_cache_creation() {
        let cache = EncodingCache::new();
        let stats = cache.stats();
        assert_eq!(stats.entries, 0);
    }

    #[test]
    fn test_cache_hit() {
        let cache = EncodingCache::new();
        let h = simple_hamming_h();
        let m1 = cache.get_or_compute(&h).unwrap();
        assert_eq!(cache.stats().entries, 1);

        let m2 = cache.get_or_compute(&h).unwrap();
        assert_eq!(cache.stats().entries, 1);

        assert!(Arc::ptr_eq(&m1, &m2));
    }

    #[test]
    fn test_cache_different_codes() {
        let cache = EncodingCache::new();

        let h1 = simple_hamming_h();

        let edges2 = vec![
            (0, 0),
            (0, 1),
            (0, 2),
            (0, 4),
            (0, 5),
            (0, 6),
            (0, 7),
            (1, 0),
            (1, 1),
            (1, 3),
            (1, 4),
            (1, 5),
            (1, 6),
            (1, 8),
            (2, 0),
            (2, 2),
            (2, 3),
            (2, 4),
            (2, 5),
            (2, 7),
            (2, 8),
            (3, 1),
            (3, 2),
            (3, 3),
            (3, 4),
            (3, 6),
            (3, 7),
            (3, 8),
        ];
        let h2 = SpBitMatrixDual::from_coo(4, 15, &edges2);

        let _m1 = cache.get_or_compute(&h1).unwrap();
        let _m2 = cache.get_or_compute(&h2).unwrap();

        assert_eq!(cache.stats().entries, 2);
    }

    #[test]
    fn test_cache_clear() {
        let cache = EncodingCache::new();
        let h = simple_hamming_h();
        let _m = cache.get_or_compute(&h).unwrap();
        assert_eq!(cache.stats().entries, 1);

        cache.clear();
        assert_eq!(cache.stats().entries, 0);
    }

    #[test]
    fn cache_and_workspaces_use_the_complete_parity_check_fingerprint() {
        let distinct =
            SpBitMatrixDual::from_coo(3, 7, &[(0, 0), (0, 1), (1, 1), (1, 2), (2, 3), (2, 6)]);
        crate::fingerprint::assert_fingerprint_contract(simple_hamming_h, distinct, |h| {
            CacheKey::from_matrix(h).fingerprint
        });
        let code = LdpcCode::from_edges(2, 3, &[(0, 0), (0, 1), (1, 0), (1, 2)]);
        assert_eq!(
            CacheKey::from_code(&code),
            CacheKey::from_matrix(code.parity_check_matrix()),
        );
    }
}
