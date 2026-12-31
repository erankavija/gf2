//! One child per durable reservation. Both clocks refer to the same kernel epoch.

use super::{invalid, Calls, DecodedBatch, PointSpec, Settings};
use rustix::time::{clock_gettime, ClockId};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Seek};
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

// Host admission assumptions and the accounting boundary are in the harness README.
const DRAIN: Duration = Duration::from_secs(1);
pub(super) const RECEIPT: Duration = Duration::from_millis(100);

pub(super) fn now() -> Duration {
    clock_gettime(ClockId::Monotonic)
        .try_into()
        .expect("nonnegative monotonic clock")
}

pub(super) fn work_window(settings: &Settings) -> io::Result<Duration> {
    Duration::try_from_secs_f64(settings.reserve() / settings.workers as f64)
        .map_err(|_| invalid("unrepresentable batch reserve"))?
        .checked_sub(DRAIN)
        .filter(|duration| !(*duration / 2).is_zero())
        .ok_or_else(|| invalid("batch reserve must exceed one second per worker"))
}

/// A single admitted range of complete calls.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Batch {
    first: u64,
    calls: u64,
    intake: Duration,
    deadline: Duration,
}

impl Batch {
    pub(super) fn new(
        settings: &Settings,
        started: Duration,
        first: u64,
        calls: u64,
    ) -> io::Result<Self> {
        let work = work_window(settings)?;
        let deadline = started
            .checked_add(work)
            .ok_or_else(|| invalid("unrepresentable batch deadline"))?;
        Ok(Self {
            first,
            calls,
            intake: started + work / 2,
            deadline,
        })
    }

    pub(super) fn accepting(self, time: Duration) -> bool {
        time < self.intake
    }

    pub(super) fn timely(self, time: Duration) -> bool {
        time < self.deadline
    }

    /// Builds the worker pool and scores the assigned calls in frame order.
    pub fn decode<W: Calls>(
        self,
        request: &super::cli::Request,
        observed: serde_json::Value,
        worker: impl FnMut() -> io::Result<W>,
    ) -> io::Result<DecodedBatch> {
        self.score(&request.settings, request.point, observed, worker, now)
    }

    pub(super) fn score<W: Calls>(
        self,
        settings: &Settings,
        point: PointSpec,
        observed: serde_json::Value,
        mut worker: impl FnMut() -> io::Result<W>,
        clock: impl Fn() -> Duration + Sync,
    ) -> io::Result<DecodedBatch> {
        let mut pool = Vec::new();
        for _ in 0..settings.workers {
            if !self.accepting(clock()) {
                return Err(expired());
            }
            pool.push(worker()?);
        }
        super::decode(
            &mut pool,
            point,
            self.first,
            self.calls,
            settings,
            observed,
            || self.accepting(clock()),
        )
    }

    pub(super) fn arm(self) -> io::Result<()> {
        if !self.accepting(now()) {
            return Err(expired());
        }
        std::thread::Builder::new().spawn(move || {
            // Independent of the supervisor, including during decoder construction.
            while let Some(left) = self.deadline.checked_sub(now()) {
                std::thread::sleep(left);
            }
            use rustix::process::{getpid, kill_process, Signal};
            let _ = kill_process(getpid(), Signal::KILL);
            std::process::abort();
        })?;
        Ok(())
    }
}

pub(super) fn expired() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "batch deadline reached; reservation retained",
    )
}

// A duplicate of this locked open file description occupies stdin across exec.
// Even a killed supervisor cannot release the fence while the child is alive.
pub(super) fn fence(directory: &Path) -> io::Result<File> {
    let file = File::open(directory)?;
    file.try_lock().map_err(io::Error::other)?;
    Ok(file)
}

pub(super) fn supervise(batch: Batch, lock: &File, args: &[String]) -> io::Result<DecodedBatch> {
    let mut output = tempfile::tempfile()?;
    // The parent also removes the adapter's temporary AList on timeout.
    let scratch = tempfile::tempdir()?;
    // The executable recorded by RunRecord, even if its path has been replaced.
    let mut child = Command::new("/proc/self/exe")
        .arg("--admitted-batch")
        .arg(serde_json::to_string(&batch)?)
        .args(args)
        .env("TMPDIR", scratch.path())
        .stdin(lock.try_clone()?)
        .stdout(output.try_clone()?)
        .spawn()?;
    reap(&mut child, batch.deadline, now)?;
    output.rewind()?;
    Ok(serde_json::from_reader(output)?)
}

fn reap(child: &mut Child, deadline: Duration, clock: impl Fn() -> Duration) -> io::Result<()> {
    loop {
        let left = deadline.saturating_sub(clock());
        let error = if left.is_zero() {
            expired()
        } else {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(io::Error::other(format!("batch child {status}"))),
                Ok(None) => {
                    std::thread::sleep(left.min(Duration::from_millis(1)));
                    continue;
                }
                Err(error) => error,
            }
        };
        let killed = child.kill();
        child.wait()?;
        killed?;
        return Err(error);
    }
}

// A normal invocation of the binary has no inherited admission descriptor.
pub(super) fn check_fence(directory: &Path) -> io::Result<()> {
    if !directory.is_dir()
        || Path::new("/proc/self/fd/0").canonicalize()? != directory.canonicalize()?
    {
        return Err(invalid("missing batch admission descriptor"));
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn expired_process_is_killed_and_reaped_before_replay() {
        let dir = tempfile::tempdir().unwrap();
        let lock = fence(dir.path()).unwrap();
        let mut child = Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stderr(lock.try_clone().unwrap())
            .spawn()
            .unwrap();
        drop(lock);
        assert!(fence(dir.path()).is_err());
        assert_eq!(
            reap(&mut child, Duration::ZERO, || Duration::ZERO)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(!child.try_wait().unwrap().unwrap().success());
        assert!(fence(dir.path()).is_ok());
    }
}
