//! Completion of stream-ordered copies on behalf of safe callers.
//!
//! A safe function that enqueues asynchronous copies holds a
//! [`StreamCompletion`] naming every [`Allocation`] those copies touch. Waiting
//! for the stream confirms completion; a failed wait retains the allocations
//! instead: [`DeviceBuffer`](super::DeviceBuffer) and
//! [`PinnedHostBuffer`](super::PinnedHostBuffer) never free a retained
//! allocation, so memory an in-flight copy may still touch outlives the copy.
//! Retained allocations stay allocated for the life of the process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::host::streams::HipStream;
use crate::HipError;

/// One HIP allocation, identified by its kind and base address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Allocation {
    /// A `hipMalloc` allocation.
    Device(usize),
    /// A `hipHostMalloc` allocation.
    PinnedHost(usize),
}

/// Set once any allocation is retained; until then no lookup takes the lock.
static ANY_RETAINED: AtomicBool = AtomicBool::new(false);

/// Every retained allocation with the failure that left its completion
/// unconfirmed. Entries are never removed: a retained allocation is never
/// freed, so its address is never reissued.
static RETAINED: Mutex<Vec<(Allocation, HipError)>> = Mutex::new(Vec::new());

fn registry() -> MutexGuard<'static, Vec<(Allocation, HipError)>> {
    // The registry holds plain data, so a poisoned lock is still consistent.
    RETAINED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn retain(allocations: &[Allocation], cause: &HipError) {
    let mut retained = registry();
    for &allocation in allocations {
        if !retained.iter().any(|(a, _)| *a == allocation) {
            retained.push((allocation, cause.clone()));
        }
    }
    ANY_RETAINED.store(true, Ordering::Release);
}

/// The failure that retained `allocation`, or `None` if it is not retained.
pub(crate) fn retained(allocation: Allocation) -> Option<HipError> {
    if !ANY_RETAINED.load(Ordering::Acquire) {
        return None;
    }
    registry()
        .iter()
        .find(|(a, _)| *a == allocation)
        .map(|(_, cause)| cause.clone())
}

/// Returns the failure that retained the first retained allocation among
/// `allocations`, so a safe path refuses staging an in-flight copy may still
/// touch.
pub(crate) fn ensure_unretained(
    allocations: impl IntoIterator<Item = Option<Allocation>>,
) -> Result<(), HipError> {
    if !ANY_RETAINED.load(Ordering::Acquire) {
        return Ok(());
    }
    match allocations.into_iter().flatten().find_map(retained) {
        Some(cause) => Err(cause),
        None => Ok(()),
    }
}

/// Reports whether the owner of `allocation` may free it; `false` for a
/// retained allocation.
pub(crate) fn may_free(allocation: Allocation) -> bool {
    let free = retained(allocation).is_none();
    #[cfg(all(test, feature = "hip"))]
    if free {
        seam::FREED.with(|freed| freed.borrow_mut().push(allocation));
    }
    free
}

/// The completion obligation of the asynchronous copies a safe function
/// enqueues on one stream.
///
/// While armed, a failed wait, or a drop whose wait fails, retains every
/// listed allocation. Declared after the buffers it lists, it drops before
/// them on an unwind, so they are released only after the stream drains.
pub(crate) struct StreamCompletion<'a> {
    stream: &'a HipStream,
    allocations: Vec<Allocation>,
    armed: bool,
}

impl<'a> StreamCompletion<'a> {
    /// Arms the obligation for copies on `stream` that touch `allocations`;
    /// `None` entries (empty buffers) are skipped.
    pub(crate) fn new(
        stream: &'a HipStream,
        allocations: impl IntoIterator<Item = Option<Allocation>>,
    ) -> Self {
        Self {
            stream,
            allocations: allocations.into_iter().flatten().collect(),
            armed: true,
        }
    }

    /// Waits for the stream. On success the obligation stays armed for copies
    /// enqueued later; on failure the allocations are retained and the
    /// obligation is discharged.
    pub(crate) fn wait(&mut self) -> Result<(), HipError> {
        if !self.armed {
            return Ok(());
        }
        let waited = self.synchronize();
        if let Err(cause) = &waited {
            retain(&self.allocations, cause);
            self.armed = false;
        }
        waited
    }

    /// Waits for the stream and discharges the obligation.
    pub(crate) fn complete(mut self) -> Result<(), HipError> {
        let waited = self.wait();
        self.armed = false;
        waited
    }

    /// Discharges the obligation after `failure` ended the enqueue sequence:
    /// waits for the stream, retaining the allocations if the wait fails, and
    /// returns the error to report. A failed wait is fatal and takes
    /// precedence over a recoverable `failure`.
    pub(crate) fn fail(mut self, failure: HipError) -> HipError {
        let reported = match self.wait() {
            Err(cause) if failure.is_recoverable() => cause,
            _ => failure,
        };
        self.armed = false;
        reported
    }

    /// [`complete`](Self::complete) after a successful `outcome`,
    /// [`fail`](Self::fail) after a failed one.
    pub(crate) fn finish<T>(self, outcome: Result<T, HipError>) -> Result<T, HipError> {
        match outcome {
            Ok(value) => self.complete().map(|()| value),
            Err(failure) => Err(self.fail(failure)),
        }
    }

    fn synchronize(&self) -> Result<(), HipError> {
        #[cfg(all(test, feature = "hip"))]
        if let Some(cause) = seam::FAIL_NEXT_WAIT.with(std::cell::Cell::take) {
            return Err(cause);
        }
        self.stream.synchronize()
    }
}

impl Drop for StreamCompletion<'_> {
    fn drop(&mut self) {
        // Reached armed only by an unwind; the panic is the reported failure.
        let _ = self.wait();
    }
}

/// Test seams: an injected wait failure and a per-thread log of freed
/// allocations.
#[cfg(all(test, feature = "hip"))]
pub(crate) mod seam {
    use super::Allocation;
    use crate::HipError;
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub(super) static FAIL_NEXT_WAIT: Cell<Option<HipError>> = const { Cell::new(None) };
        pub(super) static FREED: RefCell<Vec<Allocation>> = const { RefCell::new(Vec::new()) };
    }

    /// Makes the next [`StreamCompletion`](super::StreamCompletion) wait on
    /// this thread fail with `cause` without waiting.
    pub(crate) fn fail_next_wait(cause: HipError) {
        FAIL_NEXT_WAIT.with(|next| next.set(Some(cause)));
    }

    /// Whether this thread freed `allocation`.
    pub(crate) fn freed(allocation: Allocation) -> bool {
        FREED.with(|freed| freed.borrow().contains(&allocation))
    }

    /// A fatal failure distinct from any the runtime reports.
    pub(crate) fn injected_failure() -> HipError {
        HipError::Hip {
            code: 719,
            context: "injected stream wait failure",
        }
    }
}

#[cfg(all(test, feature = "hip"))]
mod tests {
    use super::*;
    use crate::host::{DeviceBuffer, PinnedHostBuffer};

    fn recoverable() -> HipError {
        HipError::OutOfMemory {
            device_id: 0,
            bytes_requested: 1,
        }
    }

    #[test]
    fn test_confirmed_completion_frees_allocations() {
        let stream = HipStream::new().expect("create stream");
        let device = DeviceBuffer::<u32>::new(4, 0).expect("device buffer");
        let pinned = PinnedHostBuffer::<u32>::new(4, 0).expect("pinned buffer");
        let allocations = [device.allocation(), pinned.allocation()];
        StreamCompletion::new(&stream, allocations)
            .complete()
            .expect("wait succeeds");
        drop((device, pinned));
        for allocation in allocations.into_iter().flatten() {
            assert!(retained(allocation).is_none());
            assert!(seam::freed(allocation), "{allocation:?} must be freed");
        }
    }

    #[test]
    fn test_failed_wait_retains_allocations_and_returns_failure() {
        let stream = HipStream::new().expect("create stream");
        let device = DeviceBuffer::<u32>::new(4, 0).expect("device buffer");
        let pinned = PinnedHostBuffer::<u32>::new(4, 0).expect("pinned buffer");
        let allocations = [device.allocation(), pinned.allocation()];
        seam::fail_next_wait(seam::injected_failure());
        let waited = StreamCompletion::new(&stream, allocations).complete();
        assert_eq!(waited, Err(seam::injected_failure()));
        assert_eq!(
            ensure_unretained(allocations),
            Err(seam::injected_failure())
        );
        drop((device, pinned));
        for allocation in allocations.into_iter().flatten() {
            assert!(!seam::freed(allocation), "{allocation:?} must not be freed");
        }
    }

    #[test]
    fn test_failed_wait_takes_precedence_over_recoverable_failure() {
        let stream = HipStream::new().expect("create stream");
        seam::fail_next_wait(seam::injected_failure());
        let reported = StreamCompletion::new(&stream, []).fail(recoverable());
        assert_eq!(reported, seam::injected_failure());
    }

    #[test]
    fn test_fatal_failure_is_reported_over_failed_wait() {
        let stream = HipStream::new().expect("create stream");
        let launch = HipError::Hip {
            code: 98,
            context: "launch",
        };
        seam::fail_next_wait(seam::injected_failure());
        let reported = StreamCompletion::new(&stream, []).fail(launch.clone());
        assert_eq!(reported, launch);
    }

    #[test]
    fn test_unwind_waits_and_retains_on_failed_wait() {
        let stream = HipStream::new().expect("create stream");
        let pinned = PinnedHostBuffer::<u32>::new(4, 0).expect("pinned buffer");
        let allocation = pinned.allocation();
        seam::fail_next_wait(seam::injected_failure());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _completion = StreamCompletion::new(&stream, [allocation]);
            panic!("unwind with an armed completion");
        }));
        assert!(unwound.is_err());
        assert_eq!(
            ensure_unretained([allocation]),
            Err(seam::injected_failure())
        );
    }
}
