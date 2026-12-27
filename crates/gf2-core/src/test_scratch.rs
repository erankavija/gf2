//! Canonical scratch directory for this workspace's tests, benches, and bench
//! harnesses.

use std::ops::Deref;
use std::path::{Path, PathBuf};

use tempfile::{Builder, TempDir};

#[cfg(unix)]
mod run_root;

/// Set to a non-empty value to keep every scratch tree after its test ends.
pub const KEEP_VAR: &str = "GF2_KEEP_TEST_SCRATCH";

/// Reports whether [`KEEP_VAR`] asks scratch trees to outlive their test.
pub fn keep_scratch() -> bool {
    std::env::var_os(KEEP_VAR).is_some_and(|value| !value.is_empty())
}

/// An empty directory removed when the handle drops, including during panic
/// unwinding, unless [`KEEP_VAR`] or the `keep` of [`scratch_with`] retains
/// it. Dereferences to its own path.
pub struct Scratch(TempDir);

impl Scratch {
    /// Returns the directory this handle owns.
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

impl std::fmt::Debug for Scratch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.path().fmt(formatter)
    }
}

/// Creates an empty directory with the filename prefix `prefix` on the temporary
/// filesystem. On Unix the next creation in the same base sweeps unretained
/// trees whose owner has exited.
///
/// # Panics
///
/// Panics if the directory cannot be created.
pub fn scratch(prefix: &str) -> Scratch {
    scratch_with(prefix, keep_scratch())
}

/// [`scratch`] with the keep decision supplied rather than read from the
/// environment.
///
/// # Panics
///
/// Panics if the directory cannot be created.
pub fn scratch_with(prefix: &str, keep: bool) -> Scratch {
    create(&std::env::temp_dir(), prefix, keep)
}

/// [`scratch`] rooted at `parent`, for work needing a real on-disk filesystem
/// rather than whatever `std::env::temp_dir()` is mounted on.
///
/// # Panics
///
/// Panics if the directory cannot be created.
pub fn scratch_in(parent: &Path, prefix: &str) -> Scratch {
    std::fs::create_dir_all(parent).expect("create scratch parent");
    create(parent, prefix, keep_scratch())
}

fn create(parent: &Path, prefix: &str, keep: bool) -> Scratch {
    #[cfg(unix)]
    let parent = run_root::directory(parent, keep).expect("prepare scratch directory");
    Scratch(
        Builder::new()
            .prefix(&format!("{prefix}-"))
            .disable_cleanup(keep)
            .tempdir_in(parent)
            .expect("create scratch directory"),
    )
}

/// A path whose tree is removed when the handle drops, for the two cases
/// [`Scratch`] does not cover: a directory the caller must name exactly, and a
/// path a test needs to still be absent.
///
/// [`KEEP_VAR`] controls removal unless [`ScratchPath::create_with`] supplies the choice.
pub struct ScratchPath {
    path: PathBuf,
    /// Present for [`ScratchPath::reserved`], whose removal it performs.
    root: Option<Scratch>,
    marker: Option<TempDir>,
    keep: bool,
}

impl ScratchPath {
    /// Creates `parent/name`, which must not already exist.
    ///
    /// # Panics
    ///
    /// Panics if the directory cannot be created.
    pub fn create(parent: &Path, name: &str) -> Self {
        Self::create_with(parent, name, keep_scratch(), None)
    }

    /// Creates `parent/name` with an explicit keep decision. An optional marker
    /// directory records the tree elsewhere. Drop removes the marker after
    /// removing the tree or finding it absent, and retains it if `keep` is set
    /// or removal fails.
    ///
    /// # Panics
    ///
    /// Panics if the directory already exists or cannot be created.
    pub fn create_with(parent: &Path, name: &str, keep: bool, marker: Option<TempDir>) -> Self {
        let path = parent.join(name);
        std::fs::create_dir(&path).expect("create named scratch directory");
        Self {
            path,
            root: None,
            marker,
            keep,
        }
    }

    /// Names `<fresh scratch root>/scratch` without creating it, so a caller
    /// that refuses a pre-existing path still sees one that is absent.
    ///
    /// # Panics
    ///
    /// Panics if the scratch root cannot be created.
    pub fn reserved(prefix: &str) -> Self {
        Self::reserved_with(prefix, keep_scratch())
    }

    fn reserved_with(prefix: &str, keep: bool) -> Self {
        let root = scratch_with(prefix, keep);
        let path = root.join("scratch");
        Self {
            path,
            root: Some(root),
            marker: None,
            keep,
        }
    }

    /// Returns the path this handle owns.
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
        let retain = self.keep
            || std::fs::remove_dir_all(&self.path)
                .is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound);
        if let Some(marker) = &mut self.marker {
            marker.disable_cleanup(retain);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{scratch, scratch_with, ScratchPath};
    use std::fs;

    #[test]
    fn scratch_tree_is_removed_when_the_test_panics() {
        let handle = scratch_with("gf2-scratch-panic", false);
        let path = handle.to_path_buf();
        let result = std::panic::catch_unwind(move || {
            let _handle = handle;
            panic!("scratch test panic");
        });

        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn scratch_tree_is_removed_when_the_handle_drops() {
        let path = {
            let handle = scratch_with("gf2-scratch-drop", false);
            fs::write(handle.join("occupant"), b"x").unwrap();
            handle.to_path_buf()
        };

        assert!(!path.exists());
    }

    #[test]
    fn kept_scratch_tree_survives_its_handle() {
        let handle = scratch_with("gf2-scratch-keep", true);
        let path = handle.to_path_buf();
        drop(handle);

        assert!(path.exists());
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn a_reserved_scratch_path_is_absent_and_its_tree_is_removed_on_panic() {
        let handle = ScratchPath::reserved_with("gf2-scratch-reserved-panic", false);
        let path = handle.to_path_buf();
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        let result = std::panic::catch_unwind(move || {
            let _handle = handle;
            panic!("reserved scratch test panic");
        });

        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn scratch_in_survives_a_recreated_parent() {
        let base = scratch("gf2-scratch-recreated-base");
        let parent = base.join("parent");
        drop(super::scratch_in(&parent, "first"));
        std::fs::remove_dir_all(&parent).unwrap();
        let second = super::scratch_in(&parent, "second");
        assert!(second.is_dir());
    }

    #[test]
    fn scratch_directories_are_distinct() {
        let first = scratch("gf2-scratch-distinct");
        let second = scratch("gf2-scratch-distinct");

        assert_ne!(first.path(), second.path());
        assert!(first.exists());
        assert!(second.exists());
    }
}
