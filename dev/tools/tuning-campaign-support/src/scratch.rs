//! Scratch directories for this crate's tests and its driver binary.

pub use gf2_core::test_scratch::{keep_scratch, scratch, scratch_with, Scratch, KEEP_VAR};

use std::ops::Deref;
use std::path::{Path, PathBuf};
use tempfile::{Builder, TempDir};

/// A path whose tree is removed when the handle drops, for the two cases
/// [`Scratch`] does not cover: a directory the caller must name exactly, and a
/// path a test needs to still be absent.
///
/// [`KEEP_VAR`] suppresses the removal, as it does for [`Scratch`].
pub struct ScratchPath {
    path: PathBuf,
    /// Present for [`ScratchPath::reserved`], whose removal it performs.
    root: Option<Scratch>,
    marker: Option<TempDir>,
    keep: bool,
}

impl ScratchPath {
    /// Creates `parent/name`, which must not already exist. A path outside
    /// `temp_dir()` has a marker there for the cargo-ci fixture check.
    ///
    /// # Panics
    ///
    /// Panics if the directory or its required marker cannot be created.
    pub fn create(parent: &Path, name: &str) -> Self {
        let path = parent.join(name);
        let temp_dir = std::env::temp_dir();
        let marker = (!path.starts_with(&temp_dir)).then(|| {
            Builder::new()
                .prefix(&format!("tuning-campaign-support-stage-{name}-"))
                .tempdir_in(temp_dir)
                .expect("create named scratch directory marker")
        });
        std::fs::create_dir(&path).expect("create named scratch directory");
        Self {
            path,
            root: None,
            marker,
            keep: keep_scratch(),
        }
    }

    /// Names `<fresh scratch root>/scratch` without creating it, so a caller
    /// that refuses a pre-existing path still sees one that is absent.
    ///
    /// # Panics
    ///
    /// Panics if the scratch root cannot be created.
    pub fn reserved(prefix: &str) -> Self {
        let root = scratch(prefix);
        let path = root.join("scratch");
        Self {
            path,
            root: Some(root),
            marker: None,
            keep: keep_scratch(),
        }
    }

    /// The named path; after [`Self::reserved`] nothing exists at it yet.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for ScratchPath {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for ScratchPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl std::fmt::Debug for ScratchPath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.path.fmt(formatter)
    }
}

impl Drop for ScratchPath {
    fn drop(&mut self) {
        if self.root.is_some() {
            return;
        }
        let stage_remains = self.keep
            || std::fs::remove_dir_all(&self.path)
                .is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound);
        if let Some(marker) = &mut self.marker {
            marker.disable_cleanup(stage_remains);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{scratch, scratch_with, ScratchPath};
    use std::fs;

    #[test]
    fn scratch_tree_is_removed_when_the_test_panics() {
        let handle = scratch("tuning-campaign-support-panic");
        let path = handle.to_path_buf();
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let result = std::panic::catch_unwind(move || {
            let _handle = handle;
            panic!("scratch test panic");
        });
        std::panic::set_hook(previous_hook);

        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn a_named_scratch_tree_is_removed_when_the_test_panics() {
        let parent = scratch("tuning-campaign-support-named-panic");
        let expected = parent.join("fixed-name");
        let handle = ScratchPath::create(&parent, "fixed-name");
        assert_eq!(handle.path(), expected);
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let result = std::panic::catch_unwind(move || {
            let _handle = handle;
            panic!("named scratch test panic");
        });
        std::panic::set_hook(previous_hook);

        assert!(result.is_err());
        assert!(!expected.exists());
    }

    #[test]
    fn a_reserved_scratch_path_is_absent_and_its_tree_is_removed_on_panic() {
        let handle = ScratchPath::reserved("tuning-campaign-support-reserved-panic");
        let path = handle.to_path_buf();
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let result = std::panic::catch_unwind(move || {
            let _handle = handle;
            panic!("reserved scratch test panic");
        });
        std::panic::set_hook(previous_hook);

        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn kept_scratch_tree_survives_its_handle() {
        let handle = scratch_with("tuning-campaign-support-keep", true);
        let path = handle.to_path_buf();
        drop(handle);

        assert!(path.exists());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn scratch_directories_are_distinct() {
        let first = scratch("tuning-campaign-support-distinct");
        let second = scratch("tuning-campaign-support-distinct");

        assert_ne!(first.path(), second.path());
        assert!(first.exists());
        assert!(second.exists());
    }
}
