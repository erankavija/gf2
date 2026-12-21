use super::{config::DvbConfig, parser::TestVectorFile, ConfigError, ParseError};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct TestVectorSet {
    pub config: DvbConfig,
    pub tp04: Option<TestVectorFile>,  // BCH input
    pub tp05: Option<TestVectorFile>,  // BCH output / LDPC input
    pub tp06: Option<TestVectorFile>,  // LDPC output
    pub tp07a: Option<TestVectorFile>, // Bit interleaved
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("Parse error: {0}")]
    Parse(#[from] ParseError),
    #[error("Config error: {0}")]
    Config(#[from] ConfigError),
    #[error("Configuration directory not found: {0}")]
    DirNotFound(PathBuf),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl TestVectorSet {
    /// Loads the test points under `<base_path>/<reference>_CSP`; a missing
    /// or unparsable file yields `None`.
    pub fn load(base_path: &Path, reference: &str) -> Result<Self, LoadError> {
        let config = DvbConfig::from_reference(reference)?;
        let config_dir = base_path.join(format!("{}_CSP", reference));

        if !config_dir.exists() {
            return Err(LoadError::DirNotFound(config_dir));
        }

        let tp04 = Self::load_test_point_optional(&config_dir, reference, "04");
        let tp05 = Self::load_test_point_optional(&config_dir, reference, "05");
        let tp06 = Self::load_test_point_optional(&config_dir, reference, "06");
        let tp07a = Self::load_test_point_optional(&config_dir, reference, "07a");

        Ok(TestVectorSet {
            config,
            tp04,
            tp05,
            tp06,
            tp07a,
        })
    }

    fn load_test_point_optional(
        config_dir: &Path,
        reference: &str,
        tp: &str,
    ) -> Option<TestVectorFile> {
        // The directory name drops the letter suffix: "07a" -> "TestPoint07".
        let tp_base = tp.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let test_point_dir = config_dir.join(format!("TestPoint{}", tp_base));
        let file_path = test_point_dir.join(format!("{}_TP{}_CSP.txt", reference, tp));

        if file_path.exists() {
            TestVectorFile::from_file(&file_path).ok()
        } else {
            None
        }
    }
}
