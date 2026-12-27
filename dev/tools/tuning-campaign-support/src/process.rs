//! Concurrent-drain child execution with process-group termination and adoption reaping.

use crate::campaign::{ProcessOutcome, CHILD_KILL_GRACE_SECONDS};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

static RUNNER_LOCK: Mutex<()> = Mutex::new(());

/// The captured streams and terminal state of one child process.
pub struct ProcessResult {
    /// All bytes read from the child's standard output.
    pub stdout: Vec<u8>,
    /// All bytes read from the child's standard error.
    pub stderr: Vec<u8>,
    /// The observed terminal state of the child process tree.
    pub outcome: ProcessOutcome,
    /// The error reported for the run, if any. The first error from the
    /// `started` callback, the standard-error callback or a child stream read
    /// takes precedence; when none of those occurred, the failure of writing
    /// the request to the child's standard input is reported here.
    pub callback_error: Option<io::Error>,
}

enum Stream {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    End,
    Error(io::Error),
    /// The request could not be written to the child's standard input.
    WriteFailed(io::Error),
}

fn drain(mut input: impl Read, tx: mpsc::Sender<Stream>, stderr: bool) {
    let mut buffer = [0u8; 8192];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if tx
                    .send(if stderr {
                        Stream::Stderr(buffer[..n].to_vec())
                    } else {
                        Stream::Stdout(buffer[..n].to_vec())
                    })
                    .is_err()
                {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(Stream::Error(e));
                break;
            }
        }
    }
    let _ = tx.send(Stream::End);
}

// Fresh owners do not spawn children. Process groups also contain accidental
// descendants, which are killed before a completed process can be accepted.
/// Reports whether a process group still contains a non-zombie process.
///
/// Returns an error when procfs cannot be read.
pub fn live_group(group: u32) -> io::Result<bool> {
    for entry in fs::read_dir("/proc")? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_none_or(|s| s.parse::<u32>().is_err())
        {
            continue;
        }
        let Ok(stat) = fs::read_to_string(path.join("stat")) else {
            continue;
        };
        let Some((_, tail)) = stat.rsplit_once(") ") else {
            continue;
        };
        let fields: Vec<_> = tail.split_whitespace().collect();
        if fields.get(2).and_then(|s| s.parse::<u32>().ok()) == Some(group)
            && fields.first() != Some(&"Z")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn invalid(message: impl ToString) -> io::Error {
    io::Error::other(message.to_string())
}

fn signal_group(group: u32, signal: rustix::process::Signal) -> io::Result<()> {
    match rustix::process::kill_process_group(
        rustix::process::Pid::from_raw(group as i32)
            .ok_or_else(|| invalid("invalid process group"))?,
        signal,
    ) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn signal_descendants(signal: rustix::process::Signal) -> io::Result<()> {
    let mut parentage = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let path = entry?.path();
        let Some(pid) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let stat = match fs::read_to_string(path.join("stat")) {
            Ok(stat) => stat,
            // A process can disappear after its procfs entry is enumerated or
            // opened. Linux reports either ENOENT or ESRCH at this boundary.
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let (_, tail) = stat
            .rsplit_once(')')
            .ok_or_else(|| invalid("invalid process stat"))?;
        let parent = tail
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| invalid("missing parent pid"))?
            .parse::<u32>()
            .map_err(invalid)?;
        parentage.push((pid, parent));
    }
    let mut descendants = std::collections::BTreeSet::from([std::process::id()]);
    loop {
        let before = descendants.len();
        for (pid, parent) in &parentage {
            if descendants.contains(parent) {
                descendants.insert(*pid);
            }
        }
        if descendants.len() == before {
            break;
        }
    }
    descendants.remove(&std::process::id());
    for pid in descendants {
        match rustix::process::kill_process(
            rustix::process::Pid::from_raw(pid as i32)
                .ok_or_else(|| invalid("invalid descendant PID"))?,
            signal,
        ) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn reap_adopted() -> io::Result<bool> {
    loop {
        match rustix::process::wait(rustix::process::WaitOptions::NOHANG) {
            Ok(Some(_)) => continue,
            Ok(None) => return Ok(false),
            Err(rustix::io::Errno::CHILD) => return Ok(true),
            Err(error) => return Err(error.into()),
        }
    }
}

struct ChildGuard<'a> {
    child: std::process::Child,
    group: u32,
    all_reaped: &'a AtomicBool,
    done: bool,
}

impl std::ops::Deref for ChildGuard<'_> {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for ChildGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl Drop for ChildGuard<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let _ = signal_group(self.group, rustix::process::Signal::KILL);
        let _ = signal_descendants(rustix::process::Signal::KILL);
        let _ = self.child.kill();
        let _ = self.child.wait();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(CHILD_KILL_GRACE_SECONDS) {
            if reap_adopted().unwrap_or(false) {
                self.all_reaped.store(true, Ordering::SeqCst);
                return;
            }
            let _ = signal_descendants(rustix::process::Signal::KILL);
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Runs one child under a process-wide runner lock and subreaper.
///
/// The budget is polled once before spawn and its error is returned unchanged.
/// `all_reaped` is cleared after spawn and set once every descendant is reaped.
/// `started` receives the child PID. The callback receives raw standard-error
/// chunks; its first error stops the child and is returned in `callback_error`.
/// A failure writing `input` to the child's standard input stops the child the
/// same way and is reported in `callback_error` when the callback raised no
/// error of its own; the callback keeps receiving chunks after a write failure,
/// so the caller still receives the captured streams and the observed outcome
/// of a child that exits before it reads its request. Errors from
/// spawning, stream setup, waiting, or process-tree management are returned
/// directly. The callback is not called after its first error. A `timeout` of
/// `Duration::MAX` sets no deadline.
#[allow(clippy::too_many_arguments)]
pub fn run_process(
    command: Command,
    input: &[u8],
    timeout: Duration,
    grace: Duration,
    budget: impl FnMut() -> io::Result<()>,
    all_reaped: &AtomicBool,
    started: impl FnMut(u32) -> io::Result<()>,
    stderr_callback: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<ProcessResult> {
    run_process_with_clock(
        command,
        input,
        timeout,
        grace,
        budget,
        all_reaped,
        started,
        stderr_callback,
        Instant::now,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_process_with_clock(
    mut command: Command,
    input: &[u8],
    timeout: Duration,
    grace: Duration,
    mut budget: impl FnMut() -> io::Result<()>,
    all_reaped: &AtomicBool,
    mut started: impl FnMut(u32) -> io::Result<()>,
    mut stderr_callback: impl FnMut(&[u8]) -> io::Result<()>,
    now: impl Fn() -> Instant,
) -> io::Result<ProcessResult> {
    let _runner = RUNNER_LOCK
        .lock()
        .map_err(|_| invalid("process runner lock poisoned"))?;
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))?;
    command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let begin = now();
    budget()?;
    let child = command.spawn()?;
    let mut child = ChildGuard {
        group: child.id(),
        child,
        all_reaped,
        done: false,
    };
    all_reaped.store(false, Ordering::SeqCst);
    let pid = child.id();
    let mut callback_error = started(pid).err();
    let mut write_error: Option<io::Error> = None;
    let stdin = child.stdin.take().ok_or_else(|| invalid("missing stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| invalid("missing stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| invalid("missing stderr"))?;
    let (tx, rx) = mpsc::channel();
    let input = input.to_vec();
    let write_tx = tx.clone();
    let writer = thread::spawn(move || {
        let mut stdin = stdin;
        if let Err(error) = stdin.write_all(&input) {
            let _ = write_tx.send(Stream::WriteFailed(io::Error::new(
                error.kind(),
                format!("writing the request to the child failed: {error}"),
            )));
        }
    });
    let out_tx = tx.clone();
    let err_tx = tx.clone();
    drop(tx);
    let out_thread = thread::spawn(move || drain(stdout, out_tx, false));
    let err_thread = thread::spawn(move || drain(stderr, err_tx, true));
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut ends = 0;
    let mut status = None;
    let mut stopped = None;
    let mut timed_out = false;
    let mut killed = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Stream::Stdout(bytes)) => out.extend_from_slice(&bytes),
            Ok(Stream::Stderr(bytes)) => {
                err.extend_from_slice(&bytes);
                if callback_error.is_none() {
                    callback_error = stderr_callback(&bytes).err();
                }
            }
            Ok(Stream::End) => ends += 1,
            Ok(Stream::Error(e)) => {
                if callback_error.is_none() {
                    callback_error = Some(e);
                }
            }
            Ok(Stream::WriteFailed(e)) => {
                if write_error.is_none() {
                    write_error = Some(e);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if stopped.is_none()
            && (now().duration_since(begin) >= timeout
                || callback_error.is_some()
                || write_error.is_some()
                || (status.is_some() && (live_group(pid)? || !reap_adopted()?)))
        {
            timed_out = now().duration_since(begin) >= timeout;
            signal_group(pid, rustix::process::Signal::TERM)?;
            signal_descendants(rustix::process::Signal::TERM)?;
            stopped = Some(now());
        }
        if stopped.is_some_and(|s| now().duration_since(s) >= grace) && !killed {
            signal_group(pid, rustix::process::Signal::KILL)?;
            signal_descendants(rustix::process::Signal::KILL)?;
            killed = true;
        }
        if stopped.is_some() {
            signal_descendants(if killed {
                rustix::process::Signal::KILL
            } else {
                rustix::process::Signal::TERM
            })?;
        }
        if status.is_some() && ends == 2 && !live_group(pid)? && reap_adopted()? {
            break;
        }
        if stopped.is_some_and(|s| now().duration_since(s) > grace + Duration::from_secs(1)) {
            return Err(invalid(
                "child process tree did not terminate/drain within kill grace",
            ));
        }
    }
    let status = child.wait()?;
    writer
        .join()
        .map_err(|_| invalid("stdin writer panicked"))?;
    out_thread
        .join()
        .map_err(|_| invalid("stdout reader panicked"))?;
    err_thread
        .join()
        .map_err(|_| invalid("stderr reader panicked"))?;
    // The drain loop leaves once both readers have sent their end marker, so
    // every stream chunk is already accounted for and only a write failure the
    // child's exit released at the same moment can remain on the channel.
    if write_error.is_none() {
        write_error = rx.try_iter().find_map(|message| match message {
            Stream::WriteFailed(error) => Some(error),
            _ => None,
        });
    }
    // A write failure is reported through `callback_error` only when the
    // standard-error callback itself raised none, so the callback keeps
    // receiving every chunk the child wrote after its request was refused.
    let callback_error = callback_error.or(write_error);
    child.done = true;
    all_reaped.store(true, Ordering::SeqCst);
    let elapsed_ns = u64::try_from(now().duration_since(begin).as_nanos())
        .unwrap_or(u64::MAX)
        .max(1);
    let outcome = if timed_out {
        ProcessOutcome::TimedOut {
            pid,
            elapsed_ns,
            kill_grace_exhausted: killed,
            all_descendants_reaped: true,
        }
    } else if let Some(exit_code) = status.code() {
        ProcessOutcome::Exited {
            pid,
            exit_code,
            elapsed_ns,
            all_descendants_reaped: true,
        }
    } else {
        ProcessOutcome::Signaled {
            pid,
            signal: status
                .signal()
                .ok_or_else(|| invalid("unknown process termination"))?,
            elapsed_ns,
            all_descendants_reaped: true,
        }
    };
    Ok(ProcessResult {
        stdout: out,
        stderr: err,
        outcome,
        callback_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::process::{waitpid, Pid, WaitOptions};
    use std::cell::Cell;

    fn timeout_after_ready(script: &str) -> (u32, Vec<u8>) {
        let mut command = Command::new("python3");
        command.args(["-c", script]);
        let reaped = AtomicBool::new(false);
        // Only the ready byte advances time. Reaping and draining have no deadline.
        let start = Instant::now();
        let clock = Cell::new(start);
        let timeout = Duration::from_secs(1);
        let result = run_process_with_clock(
            command,
            b"",
            timeout,
            Duration::ZERO,
            || Ok(()),
            &reaped,
            |_| Ok(()),
            |bytes| {
                if bytes != b"R" {
                    return Err(io::Error::other("unexpected child diagnostic"));
                }
                clock.set(start + timeout);
                Ok(())
            },
            || clock.get(),
        )
        .unwrap();
        assert_eq!(result.stderr, b"R");
        assert!(result.callback_error.is_none());
        assert!(reaped.load(Ordering::SeqCst));
        let ProcessOutcome::TimedOut {
            pid,
            kill_grace_exhausted: true,
            all_descendants_reaped: true,
            ..
        } = result.outcome
        else {
            panic!("unexpected outcome: {:?}", result.outcome);
        };
        (pid, result.stdout)
    }

    #[test]
    fn kill_grace_handles_a_child_ignoring_term() {
        timeout_after_ready(
            "import os, signal; signal.signal(signal.SIGTERM, signal.SIG_IGN); os.write(2, b'R'); signal.pause()",
        );
    }

    fn assert_descendant_reaped(setup: &str) {
        let (parent, stdout) = timeout_after_ready(&format!(
            "import os, signal
if os.fork() == 0:
    {setup}
    os.write(1, str(os.getpid()).encode())
    os.write(2, b'R')
signal.pause()"
        ));
        let descendant: u32 = std::str::from_utf8(&stdout).unwrap().parse().unwrap();
        assert_ne!(parent, descendant);
        let pid = Pid::from_raw(descendant as i32).unwrap();
        assert!(matches!(
            waitpid(Some(pid), WaitOptions::NOHANG),
            Err(rustix::io::Errno::CHILD)
        ));
    }

    #[test]
    fn timeout_reaps_an_escaped_descendant() {
        assert_descendant_reaped("os.setsid()");
    }

    #[test]
    fn timeout_kills_descendant_holding_pipes() {
        assert_descendant_reaped("pass");
    }

    #[test]
    fn stderr_callback_failure_still_drains_and_reaps() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            "import os, signal; os.write(2, b'bad'); signal.pause()",
        ]);
        let reaped = AtomicBool::new(false);
        let now = Instant::now();
        let result = run_process_with_clock(
            command,
            b"",
            Duration::MAX,
            Duration::ZERO,
            || Ok(()),
            &reaped,
            |_| Ok(()),
            |_| Err(io::Error::other("bad progress")),
            || now,
        )
        .unwrap();
        assert_eq!(result.stderr, b"bad");
        assert_eq!(result.callback_error.unwrap().to_string(), "bad progress");
        assert!(reaped.load(Ordering::SeqCst));
        assert!(matches!(
            result.outcome,
            ProcessOutcome::Signaled {
                all_descendants_reaped: true,
                ..
            }
        ));
    }
}
