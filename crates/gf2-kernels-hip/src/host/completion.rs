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

/// Device addresses are scoped to their allocating device. Pinned addresses
/// belong to the process address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Allocation {
    /// A `hipMalloc` allocation.
    Device { device_id: i32, address: usize },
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
    RETAINED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn retain(allocations: impl IntoIterator<Item = Option<Allocation>>, cause: &HipError) {
    let mut retained = registry();
    for allocation in allocations.into_iter().flatten() {
        if !retained.iter().any(|(a, _)| *a == allocation) {
            retained.push((allocation, cause.clone()));
        }
    }
    ANY_RETAINED.store(!retained.is_empty(), Ordering::Release);
}

pub(crate) fn ensure_unretained(
    allocations: impl IntoIterator<Item = Option<Allocation>>,
) -> Result<(), HipError> {
    if !ANY_RETAINED.load(Ordering::Acquire) {
        return Ok(());
    }
    let retained = registry();
    for allocation in allocations.into_iter().flatten() {
        if let Some((_, cause)) = retained.iter().find(|(a, _)| *a == allocation) {
            return Err(cause.clone());
        }
    }
    Ok(())
}

/// Only an armed guard waits in Drop. A per-iteration wait may fail before
/// the enclosing operation finishes, so preserve its error for that caller.
enum State<'a> {
    Pending(&'a HipStream),
    Failed(HipError),
    Complete,
}

/// Declared after the allocation owners (or first in an owning handle) so
/// that even an unwind drains the stream or retains its storage before drop.
pub(crate) struct StreamCompletion<'a, I: IntoIterator<Item = Option<Allocation>> + Clone> {
    state: State<'a>,
    allocations: I,
}

impl<'a, I: IntoIterator<Item = Option<Allocation>> + Clone> StreamCompletion<'a, I> {
    pub(crate) fn new(stream: &'a HipStream, allocations: I) -> Self {
        Self {
            state: State::Pending(stream),
            allocations,
        }
    }

    /// A successful intermediate wait leaves the guard armed for more work.
    pub(crate) fn wait(&mut self) -> Result<(), HipError> {
        match &self.state {
            State::Failed(cause) => Err(cause.clone()),
            State::Complete => Ok(()),
            State::Pending(stream) => stream.synchronize().inspect_err(|cause| {
                retain(self.allocations.clone(), cause);
                self.state = State::Failed(cause.clone());
            }),
        }
    }

    pub(crate) fn complete(mut self) -> Result<(), HipError> {
        let waited = self.wait();
        self.state = State::Complete;
        waited
    }

    pub(crate) fn fail(self, failure: HipError) -> HipError {
        match self.complete() {
            Err(cause) if failure.is_recoverable() => cause,
            _ => failure,
        }
    }

    pub(crate) fn finish<T>(self, outcome: Result<T, HipError>) -> Result<T, HipError> {
        match outcome {
            Ok(value) => self.complete().map(|()| value),
            Err(failure) => Err(self.fail(failure)),
        }
    }
}

impl<I: IntoIterator<Item = Option<Allocation>> + Clone> Drop for StreamCompletion<'_, I> {
    fn drop(&mut self) {
        if matches!(self.state, State::Pending(_)) {
            // An unwind or an abandoned owning handle has no Result channel.
            // wait registers the allocations before their owners can drop.
            let _ = self.wait();
        }
    }
}

/// Thread-local fault injection and observation of transfer, wait and free order.
#[cfg(all(test, feature = "hip"))]
pub(crate) mod seam {
    use super::Allocation;
    use crate::HipError;
    use std::cell::{Cell, RefCell};

    #[derive(Clone, Copy)]
    enum Operation {
        Copy {
            stream: usize,
            endpoints: [Option<Allocation>; 2],
        },
        Wait(usize),
        Free(Allocation),
    }

    enum AfterCopy {
        Fail(HipError),
        Panic,
    }

    thread_local! {
        static OPERATIONS: RefCell<Vec<Operation>> = const { RefCell::new(Vec::new()) };
        static AFTER_COPY: Cell<Option<AfterCopy>> = const { Cell::new(None) };
        static NEXT_WAIT: Cell<Option<Result<(), HipError>>> = const { Cell::new(None) };
    }

    pub(crate) fn fail_next_wait(cause: HipError) {
        NEXT_WAIT.with(|next| next.set(Some(Err(cause))));
    }

    pub(crate) fn on_wait(stream: &super::HipStream) -> Option<Result<(), HipError>> {
        OPERATIONS.with_borrow_mut(|ops| ops.push(Operation::Wait(stream.as_raw() as usize)));
        NEXT_WAIT.with(Cell::take)
    }

    pub(super) fn succeed_next_wait() {
        NEXT_WAIT.with(|next| next.set(Some(Ok(()))));
    }

    pub(crate) fn assert_waited_on(stream: &super::HipStream) {
        assert_wait_order(stream.as_raw() as usize);
    }

    pub(crate) fn assert_completed_copies() {
        let stream = OPERATIONS
            .with_borrow(|ops| {
                ops.iter().find_map(|op| match op {
                    Operation::Copy { stream, .. } => Some(*stream),
                    _ => None,
                })
            })
            .expect("expected an asynchronous copy");
        assert_wait_order(stream);
    }

    fn assert_wait_order(expected: usize) {
        OPERATIONS.with_borrow(|ops| {
            let last_wait = ops
                .iter()
                .rposition(|op| matches!(op, Operation::Wait(_)))
                .expect("missing stream wait");
            for (i, op) in ops.iter().enumerate() {
                match op {
                    Operation::Copy { stream, .. } => {
                        assert_eq!(*stream, expected);
                        assert!(i < last_wait, "copy followed the last wait");
                    }
                    Operation::Wait(stream) => assert_eq!(*stream, expected),
                    Operation::Free(_) => assert!(i > last_wait, "storage freed before final wait"),
                }
            }
        });
    }

    pub(crate) fn fail_after_copy(cause: HipError) {
        AFTER_COPY.with(|next| next.set(Some(AfterCopy::Fail(cause))));
    }

    pub(crate) fn panic_after_copy() {
        AFTER_COPY.with(|next| next.set(Some(AfterCopy::Panic)));
    }

    pub(crate) fn copied(
        stream: &super::HipStream,
        endpoints: [Option<Allocation>; 2],
    ) -> Result<(), HipError> {
        OPERATIONS.with_borrow_mut(|ops| {
            ops.push(Operation::Copy {
                stream: stream.as_raw() as usize,
                endpoints,
            })
        });
        match AFTER_COPY.with(Cell::take) {
            Some(AfterCopy::Fail(cause)) => Err(cause),
            Some(AfterCopy::Panic) => panic!("injected panic after copy"),
            None => Ok(()),
        }
    }

    pub(crate) fn start_recording() {
        OPERATIONS.with_borrow_mut(Vec::clear);
    }

    pub(crate) fn assert_copies_retained() {
        assert_completed_copies();
        OPERATIONS.with_borrow(|history| {
            for op in history {
                if let Operation::Copy { endpoints, .. } = op {
                    for &endpoint in endpoints.iter().flatten() {
                        assert!(!history
                            .iter()
                            .any(|op| matches!(op, Operation::Free(a) if *a == endpoint)));
                        assert_eq!(
                            super::ensure_unretained([Some(endpoint)]),
                            Err(injected_failure())
                        );
                    }
                }
            }
        });
    }

    pub(crate) fn record_free(allocation: Allocation) {
        OPERATIONS.with_borrow_mut(|ops| ops.push(Operation::Free(allocation)));
    }

    pub(crate) fn freed(allocation: Allocation) -> bool {
        free_count(allocation) != 0
    }

    pub(crate) fn free_count(allocation: Allocation) -> usize {
        OPERATIONS.with_borrow(|ops| {
            ops.iter()
                .filter(|op| matches!(op, Operation::Free(a) if *a == allocation))
                .count()
        })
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
    fn unwind_waits_before_releasing_storage() {
        struct Owner(Allocation);
        impl Drop for Owner {
            fn drop(&mut self) {
                seam::record_free(self.0);
            }
        }
        let stream = HipStream::default_stream_for_test();
        seam::succeed_next_wait();
        let unwind = std::panic::catch_unwind(|| {
            let owner = Owner(Allocation::PinnedHost(1));
            let _pending = StreamCompletion::new(&stream, [Some(owner.0)]);
            panic!("unwind with pending copies");
        });
        assert!(unwind.is_err());
        seam::assert_waited_on(&stream);
        assert!(seam::freed(Allocation::PinnedHost(1)));
    }

    #[test]
    fn failed_iteration_cannot_report_completion_on_retry() {
        let stream = HipStream::default_stream_for_test();
        let allocation = Some(Allocation::Device {
            device_id: 0,
            address: 1,
        });
        let mut pending = StreamCompletion::new(&stream, [allocation]);
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(pending.wait(), Err(seam::injected_failure()));
        assert_eq!(pending.complete(), Err(seam::injected_failure()));
        std::thread::spawn(move || {
            assert_eq!(
                ensure_unretained([allocation]),
                Err(seam::injected_failure())
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn failed_wait_survives_registry_poison_and_distinguishes_devices() {
        let _ = std::panic::catch_unwind(|| {
            let _lock = registry();
            panic!("poison registry");
        });
        let stream = HipStream::default_stream_for_test();
        let device = |device_id| {
            Some(Allocation::Device {
                device_id,
                address: 7,
            })
        };
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(
            StreamCompletion::new(&stream, [device(0)]).complete(),
            Err(seam::injected_failure())
        );
        assert_eq!(
            ensure_unretained([device(0)]),
            Err(seam::injected_failure())
        );
        assert_eq!(
            ensure_unretained([device(1), Some(Allocation::PinnedHost(7))]),
            Ok(())
        );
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
        assert_eq!(ensure_unretained(allocations), Ok(()));
        drop((device, pinned));
        seam::assert_waited_on(&stream);
        for allocation in allocations.into_iter().flatten() {
            assert_eq!(seam::free_count(allocation), 1, "{allocation:?}");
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
        assert_eq!(device.copy_from_host(&[2]), Err(seam::injected_failure()));
        assert_eq!(device.copy_to_host(&mut [0]), Err(seam::injected_failure()));
        std::thread::spawn(move || {
            drop((device, pinned));
            for allocation in allocations.into_iter().flatten() {
                assert!(!seam::freed(allocation), "{allocation:?} must not be freed");
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn test_failed_wait_takes_precedence_over_recoverable_failure() {
        let stream = HipStream::default_stream_for_test();
        seam::fail_next_wait(seam::injected_failure());
        let reported = StreamCompletion::new(&stream, []).fail(recoverable());
        assert_eq!(reported, seam::injected_failure());
        assert!(!reported.is_recoverable());
    }

    #[test]
    fn test_fatal_failure_is_reported_over_failed_wait() {
        let stream = HipStream::default_stream_for_test();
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
            let pinned = pinned;
            let _completion = StreamCompletion::new(&stream, [pinned.allocation()]);
            panic!("unwind with an armed completion");
        }));
        assert!(unwound.is_err());
        seam::assert_waited_on(&stream);
        assert!(!seam::freed(allocation.unwrap()));
        assert_eq!(
            ensure_unretained([allocation]),
            Err(seam::injected_failure())
        );
    }
}
