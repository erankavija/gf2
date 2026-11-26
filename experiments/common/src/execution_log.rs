//! Durable JSON-lines appends, as used by permanent-statistics campaigns.

#[cfg(not(test))]
use crate::create_durable;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use serde::{de::DeserializeOwned, Serialize};
#[cfg(test)]
use tests::create_durable;

/// An append-only campaign log, exclusively locked until dropped.
pub struct ExecutionLog(File);

impl ExecutionLog {
    /// Opens or creates a log, durably creating its parent directories.
    ///
    /// # Errors
    /// Fails on filesystem errors or when another writer holds the lock.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            create_durable(parent)?;
        }
        let file = OpenOptions::new()
            .append(true)
            .read(true)
            .create(true)
            .open(path)?;
        file.try_lock().map_err(io::Error::other)?;
        if let Some(parent) = path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(Self(file))
    }

    /// Appends and syncs an event, separating it from any interrupted append.
    ///
    /// # Errors
    /// Fails if serialization, writing, or syncing fails.
    pub fn append<E: Serialize>(&mut self, event: &E) -> io::Result<()> {
        let mut bytes = vec![b'\n'];
        serde_json::to_writer(&mut bytes, event)?;
        bytes.push(b'\n');
        self.0.write_all(&bytes)?;
        self.0.sync_all()
    }

    /// Replays complete events in order, ignoring empty lines and incomplete
    /// JSON values, including torn appends before later complete records.
    /// Missing logs replay as empty. Call while holding the log's writer lock.
    ///
    /// Uses memory linear in the log size.
    ///
    /// # Errors
    /// Fails on reading errors or malformed JSON other than an incomplete value.
    pub fn read<E: DeserializeOwned>(path: &Path) -> io::Result<Vec<E>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut events = Vec::new();
        for line in bytes
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            match serde_json::from_slice(line) {
                Ok(event) => events.push(event),
                Err(error) if error.is_eof() => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static FAIL_PREPARATION: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn create_durable(directory: &Path) -> io::Result<()> {
        if FAIL_PREPARATION.with(Cell::get) {
            return Err(io::Error::other("injected ancestor sync failure"));
        }
        crate::create_durable(directory)
    }

    #[test]
    fn ancestor_sync_failure_prevents_opening_or_acknowledging_log_progress() {
        for already_exists in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let parent = directory.path().join("unsynced/ancestors/output");
            if already_exists {
                fs::create_dir_all(&parent).unwrap();
            }
            let path = parent.join("execution.jsonl");
            FAIL_PREPARATION.with(|fault| fault.set(true));
            let opened = ExecutionLog::open(&path);
            FAIL_PREPARATION.with(|fault| fault.set(false));
            assert!(
                matches!(opened, Err(ref error) if error.to_string().contains("ancestor sync failure"))
            );
            assert!(!path.exists());
            let mut log = ExecutionLog::open(&path).unwrap();
            log.append(&"acknowledged progress").unwrap();
            assert_eq!(
                ExecutionLog::read::<String>(&path).unwrap(),
                ["acknowledged progress"]
            );
        }
    }

    #[test]
    fn appends_preserve_the_exact_record_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("execution.jsonl");
        let mut log = ExecutionLog::open(&path).unwrap();
        log.append(&vec![1, 2]).unwrap();
        log.append(&vec![3, 4]).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"\n[1,2]\n\n[3,4]\n");
    }

    #[test]
    fn read_skips_a_torn_final_record_without_changing_the_log() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("execution.jsonl");
        let mut log = ExecutionLog::open(&path).unwrap();
        log.append(&vec![1, 2]).unwrap();
        log.0.write_all(b"\n[3,").unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(ExecutionLog::read::<Vec<u32>>(&path).unwrap(), [vec![1, 2]]);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn read_preserves_missing_empty_and_malformed_record_behavior() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("execution.jsonl");
        assert!(ExecutionLog::read::<Vec<u32>>(&path).unwrap().is_empty());
        let _log = ExecutionLog::open(&path).unwrap();
        assert!(ExecutionLog::read::<Vec<u32>>(&path).unwrap().is_empty());
        fs::write(&path, b"\n\n[1,2]\n\n[3,4]").unwrap();
        assert_eq!(
            ExecutionLog::read::<Vec<u32>>(&path).unwrap(),
            [vec![1, 2], vec![3, 4]]
        );
        fs::write(&path, b"\n[1,2]\nnot JSON\n").unwrap();
        assert!(ExecutionLog::read::<Vec<u32>>(&path).is_err());
    }

    #[test]
    fn interrupted_append_preserves_progress_and_excludes_another_writer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/execution.jsonl");
        let mut log = ExecutionLog::open(&path).unwrap();
        log.append(&vec![1, 2]).unwrap();
        assert!(ExecutionLog::open(&path).is_err());
        log.0.write_all(b"\n[3,").unwrap();
        log.append(&vec![4, 5]).unwrap();
        assert_eq!(
            ExecutionLog::read::<Vec<u32>>(&path).unwrap(),
            [vec![1, 2], vec![4, 5]]
        );
        drop(log);
        assert!(ExecutionLog::open(&path).is_ok());
    }
}
