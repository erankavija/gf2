//! Stream-owned storage and completion of safe HIP submissions.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::host::alloc::Owner;
use crate::host::streams::HipStream;
use crate::host::DeviceId;
use crate::HipError;

/// Device addresses are scoped to their allocating device. Pinned addresses
/// belong to the process address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Allocation {
    /// A `hipMalloc` allocation.
    Device { device_id: DeviceId, address: usize },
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

fn retain(allocations: impl Iterator<Item = Allocation>, cause: &HipError) {
    let mut retained = registry();
    for allocation in allocations {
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

pub(crate) fn check_owners<'a>(
    owners: impl IntoIterator<Item = Option<&'a Owner>>,
) -> Result<(), HipError> {
    ensure_unretained(owners.into_iter().map(|owner| owner.map(|o| o.id())))
}

/// Three inline operands cover staged AWGN. One inline parked batch covers
/// a single waiter. Both lists can grow without a fixed limit.
struct InlineList<T, const N: usize> {
    slots: [Option<T>; N],
    overflow: Vec<T>,
}

impl<T, const N: usize> Default for InlineList<T, N> {
    fn default() -> Self {
        Self {
            slots: [const { None }; N],
            overflow: Vec::new(),
        }
    }
}

impl<T, const N: usize> InlineList<T, N> {
    fn iter(&self) -> impl Iterator<Item = &T> {
        self.slots.iter().flatten().chain(&self.overflow)
    }

    fn push_with(&mut self, value: impl FnOnce() -> T) {
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(value());
        } else {
            self.overflow.reserve(1);
            self.overflow.push(value());
        }
    }

    fn remove(&mut self, matches: impl Fn(&T) -> bool) -> Option<T> {
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(&matches) {
                return slot.take();
            }
        }
        let index = self.overflow.iter().position(matches)?;
        Some(self.overflow.swap_remove(index))
    }
}

type Batch = InlineList<Owner, 3>;

#[derive(Default)]
pub(crate) struct Pending {
    fresh: Batch,
    parked: InlineList<(u64, Batch), 1>,
    next_wait: u64,
    failure: Option<HipError>,
}

impl Pending {
    /// Called under the submission lock after checking this operand set against the registry.
    pub(crate) fn register<'a>(&mut self, owners: impl IntoIterator<Item = Option<&'a Owner>>) {
        for owner in owners.into_iter().flatten() {
            if !self
                .fresh
                .iter()
                .any(|pending| std::sync::Arc::ptr_eq(pending, owner))
            {
                self.fresh.push_with(|| owner.clone());
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct StreamState(Mutex<Pending>);

impl StreamState {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        // A panic during submission leaves the whole registered batch pending.
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn admit(&self) -> Result<MutexGuard<'_, Pending>, HipError> {
        let state = self.lock();
        if let Some(cause) = &state.failure {
            return Err(cause.clone());
        }
        Ok(state)
    }

    pub(crate) fn submit<'a>(
        &self,
        operands: impl IntoIterator<Item = Option<&'a Owner>, IntoIter: Clone>,
    ) -> Result<MutexGuard<'_, Pending>, HipError> {
        let mut state = self.admit()?;
        let operands = operands.into_iter();
        check_owners(operands.clone())?;
        state.register(operands);
        Ok(state)
    }

    pub(super) fn wait(
        &self,
        raw_wait: impl FnOnce() -> Result<(), HipError>,
        on_first_failure: impl FnOnce(&HipError),
    ) -> Result<(), HipError> {
        let id = {
            let mut state = self.lock();
            if let Some(cause) = &state.failure {
                return Err(cause.clone());
            }
            // With a private move-out W1 takes A and pauses before HIP. W2
            // takes the empty list, fails and returns while A is absent from
            // the registry and passes a safe reuse check. Park A on the stream.
            let mut id = state.next_wait;
            while state.parked.iter().any(|(other, _)| *other == id) {
                id = id.wrapping_add(1);
            }
            state.next_wait = id.wrapping_add(1);
            let Pending { fresh, parked, .. } = &mut *state;
            parked.push_with(|| (id, std::mem::take(fresh)));
            id
        };

        let outcome = raw_wait();
        #[cfg(all(test, feature = "hip"))]
        seam::after_raw_return();
        let mut state = self.lock();
        match outcome {
            Ok(()) => {
                let completed = state.parked.remove(|(other, _)| *other == id);
                drop(state);
                drop(completed);
                Ok(())
            }
            Err(cause) => {
                if let Some(first) = &state.failure {
                    return Err(first.clone());
                }
                retain(
                    state
                        .fresh
                        .iter()
                        .chain(state.parked.iter().flat_map(|(_, batch)| batch.iter()))
                        .map(|owner| owner.id()),
                    &cause,
                );
                state.failure = Some(cause.clone());
                let fresh = std::mem::take(&mut state.fresh);
                let parked = std::mem::take(&mut state.parked);
                #[cfg(all(test, feature = "hip"))]
                seam::after_publication();
                drop(state);
                drop((fresh, parked));
                on_first_failure(&cause);
                Err(cause)
            }
        }
    }

    pub(super) fn needs_teardown_wait(&mut self) -> bool {
        let state = self
            .0
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner());
        state.fresh.iter().next().is_some() || state.parked.iter().next().is_some()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum CompletionTarget<'a> {
    Explicit(&'a HipStream),
    Device(&'a StreamState),
}

impl<'a> CompletionTarget<'a> {
    pub(crate) fn state(self) -> &'a StreamState {
        match self {
            Self::Explicit(stream) => &stream.pending,
            Self::Device(state) => state,
        }
    }

    pub(super) fn wait(self, on_first_failure: impl FnOnce(&HipError)) -> Result<(), HipError> {
        self.state().wait(
            || match self {
                Self::Explicit(stream) => stream.raw_wait(),
                Self::Device(_) => super::device::raw_wait(),
            },
            on_first_failure,
        )
    }

    pub(crate) fn completion(self) -> StreamCompletion<'a> {
        StreamCompletion { stream: Some(self) }
    }
}

/// An armed guard confirms completion on finish, abandonment or unwind.
/// Declare the guard before the submission lock and arm it after admission,
/// so unwinding releases the lock before cleanup waits.
pub(crate) struct StreamCompletion<'a> {
    stream: Option<CompletionTarget<'a>>,
}

impl<'a> StreamCompletion<'a> {
    pub(crate) fn new(stream: &'a HipStream) -> Self {
        CompletionTarget::Explicit(stream).completion()
    }

    pub(crate) fn disarm(mut self) {
        self.stream = None;
    }

    pub(crate) fn wait(&self) -> Result<(), HipError> {
        self.stream.expect("armed completion").wait(|_| {})
    }

    pub(crate) fn complete(mut self) -> Result<(), HipError> {
        self.stream.take().expect("armed completion").wait(|_| {})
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

impl Drop for StreamCompletion<'_> {
    fn drop(&mut self) {
        if let Some(stream) = self.stream {
            let _ = stream.wait(cleanup_diagnostic);
        }
    }
}

pub(super) fn cleanup_diagnostic(cause: &HipError) {
    tracing::error!(%cause, "HIP stream cleanup failed");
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
        Kernel {
            stream: usize,
            operand: Allocation,
        },
        Wait(usize),
        Free(Allocation),
        Allocated(Allocation),
    }

    enum AfterCopy {
        Fail(HipError),
        Panic,
    }

    #[derive(Clone, Copy, Eq, PartialEq)]
    pub(super) enum Point {
        Parked,
        Returned,
        Published,
    }

    thread_local! {
        static PAUSES: RefCell<Vec<(Point, std::sync::Arc<std::sync::Barrier>)>> = const { RefCell::new(Vec::new()) };
        static SKIP_WAITS: Cell<usize> = const { Cell::new(0) };
        static OPERATIONS: RefCell<Vec<Operation>> = const { RefCell::new(Vec::new()) };
        static AFTER_COPY: Cell<Option<AfterCopy>> = const { Cell::new(None) };
        static LAUNCH_ERROR: Cell<Option<&'static str>> = const { Cell::new(None) };
        static NEXT_WAIT: Cell<Option<Result<(), HipError>>> = const { Cell::new(None) };
    }

    pub(super) fn pause_at(point: Point, barrier: std::sync::Arc<std::sync::Barrier>) {
        PAUSES.with_borrow_mut(|pauses| pauses.push((point, barrier)));
    }

    fn pause(point: Point) {
        let barrier = PAUSES.with_borrow_mut(|pauses| {
            let index = pauses.iter().position(|(p, _)| *p == point)?;
            Some(pauses.swap_remove(index).1)
        });
        if let Some(barrier) = barrier {
            barrier.wait();
            barrier.wait();
        }
    }

    pub(super) fn after_raw_return() {
        pause(Point::Returned);
    }
    pub(super) fn after_publication() {
        pause(Point::Published);
    }

    pub(crate) fn allow_real_waits_before_injection(n: usize) {
        SKIP_WAITS.with(|skip| skip.set(n));
    }

    /// Hold while injecting failures on real HIP streams or checking retention
    /// after free. HIP can reissue a freed address to another test, whose
    /// failed wait would then publish the new allocation under the same key.
    pub(crate) fn lock_retention_tests() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn allocated(id: Allocation) {
        OPERATIONS.with_borrow_mut(|ops| ops.push(Operation::Allocated(id)));
    }

    pub(crate) fn after_hip_call(context: &'static str) -> Result<(), HipError> {
        LAUNCH_ERROR.with(|next| {
            if next.get() == Some(context) {
                next.set(None);
                return Err(HipError::Hip { code: 98, context });
            }
            Ok(())
        })
    }

    /// Run the real launch and inject an error at the named submitting HIP call.
    /// Each injected device failure needs a fresh map because the error is sticky.
    pub(crate) fn check_device_launch<T>(
        context: &'static str,
        expected_allocations: usize,
        intermediate_waits: usize,
        launch: impl Fn() -> Result<T, HipError>,
    ) {
        let _guard = lock_retention_tests();
        for failure_context in [None, Some(context)] {
            let intermediate = if failure_context.is_some() {
                0
            } else {
                intermediate_waits
            };
            for fail_at in std::iter::once(None).chain((0..=intermediate).map(Some)) {
                let wait_error = fail_at.is_some();
                super::super::device::with_test_devices(Default::default(), || {
                    start_recording();
                    LAUNCH_ERROR.with(|next| next.set(failure_context));
                    let expected_waits = fail_at.unwrap_or(intermediate) + 1;
                    if let Some(index) = fail_at {
                        allow_real_waits_before_injection(index);
                        fail_next_wait(injected_failure());
                    }
                    let outcome = launch().err();
                    let expected = failure_context
                        .map(|context| HipError::Hip { code: 98, context })
                        .or_else(|| wait_error.then(injected_failure));
                    assert_eq!(outcome, expected, "{context}");
                    assert_eq!(wait_count(), expected_waits, "{context}");
                    if wait_error {
                        assert_eq!(crate::host::synchronize_device(), Err(injected_failure()));
                        assert_eq!(wait_count(), expected_waits);
                    }
                    assert_wait_order(0);
                    assert_device_frees(context, expected_allocations, wait_error);
                    if wait_error {
                        LAUNCH_ERROR.with(|next| next.set(Some(context)));
                        assert_eq!(launch().err(), Some(injected_failure()));
                        assert_eq!(LAUNCH_ERROR.with(Cell::take), Some(context));
                        assert_eq!(wait_count(), expected_waits);
                    }
                });
            }
        }
    }

    fn assert_device_frees(context: &str, expected_operands: usize, wait_failed: bool) {
        let allocations: Vec<_> = OPERATIONS.with_borrow(|ops| {
            ops.iter()
                .filter_map(|op| match op {
                    Operation::Allocated(id) => Some(*id),
                    _ => None,
                })
                .collect()
        });
        // The check-row helper borrows four buffers from a full decoder.
        // The other blocking fixtures allocate only the expected operand set.
        let operands = kernel_operands();
        let is_operand = |id: &Allocation| operands.is_empty() || operands.contains(id);
        assert_eq!(
            allocations.iter().filter(|id| is_operand(id)).count(),
            expected_operands
        );
        for id in allocations {
            let retained = wait_failed && is_operand(&id);
            let expected = if retained {
                Err(injected_failure())
            } else {
                Ok(())
            };
            assert_eq!(
                super::ensure_unretained([Some(id)]),
                expected,
                "{context}: {id:?}"
            );
            assert_eq!(free_count(id), usize::from(!retained), "{context}: {id:?}");
        }
    }

    pub(crate) fn fail_next_wait(cause: HipError) {
        NEXT_WAIT.with(|next| next.set(Some(Err(cause))));
    }

    pub(crate) fn on_wait(stream: &super::HipStream) -> Option<Result<(), HipError>> {
        on_raw_wait(stream.as_raw() as usize)
            .or_else(|| stream.as_raw().is_null().then_some(Ok(())))
    }

    pub(in crate::host) fn on_device_wait() -> Option<Result<(), HipError>> {
        on_raw_wait(0)
    }

    fn on_raw_wait(handle: usize) -> Option<Result<(), HipError>> {
        OPERATIONS.with_borrow_mut(|ops| ops.push(Operation::Wait(handle)));
        pause(Point::Parked);
        if SKIP_WAITS.with(|skip| skip.replace(skip.get().saturating_sub(1))) > 0 {
            return None;
        }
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
                    Operation::Kernel { stream, .. } => {
                        assert_eq!(*stream, expected);
                        assert!(i < last_wait, "kernel followed the last wait");
                    }
                    Operation::Wait(stream) => assert_eq!(*stream, expected),
                    Operation::Allocated(_) => {}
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

    pub(crate) fn kernel(
        stream: &super::HipStream,
        operands: impl IntoIterator<Item = Option<Allocation>>,
    ) {
        kernel_on(stream.as_raw() as usize, operands);
    }

    pub(crate) fn kernel_on(stream: usize, operands: impl IntoIterator<Item = Option<Allocation>>) {
        OPERATIONS.with_borrow_mut(|ops| {
            ops.extend(
                operands
                    .into_iter()
                    .flatten()
                    .map(|operand| Operation::Kernel { stream, operand }),
            );
        });
    }

    pub(crate) fn wait_count() -> usize {
        OPERATIONS.with_borrow(|ops| {
            ops.iter()
                .filter(|op| matches!(op, Operation::Wait(_)))
                .count()
        })
    }

    pub(crate) fn kernel_operands() -> Vec<Allocation> {
        OPERATIONS.with_borrow(|ops| {
            ops.iter()
                .filter_map(|op| match op {
                    Operation::Kernel { operand, .. } => Some(*operand),
                    _ => None,
                })
                .collect()
        })
    }

    fn copy_endpoints() -> Vec<Allocation> {
        OPERATIONS.with_borrow(|ops| {
            ops.iter()
                .filter_map(|op| match op {
                    Operation::Copy { endpoints, .. } => Some(*endpoints),
                    _ => None,
                })
                .flatten()
                .flatten()
                .collect()
        })
    }

    pub(crate) fn assert_operands_retained() {
        assert_completed_copies();
        for operand in copy_endpoints().into_iter().chain(kernel_operands()) {
            assert!(!freed(operand), "{operand:?}");
            assert_eq!(
                super::ensure_unretained([Some(operand)]),
                Err(injected_failure())
            );
        }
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

    fn synthetic(id: Allocation) -> Owner {
        crate::host::alloc::Storage::synthetic(id)
    }

    use seam::Point;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn allocation() -> Owner {
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(1024);
        synthetic(Allocation::PinnedHost(NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    fn gate() -> Arc<Barrier> {
        Arc::new(Barrier::new(2))
    }

    /// Returns once the waiter has parked and is paused before its raw wait.
    fn parked_wait<T: Send + 'static>(
        stream: &Arc<HipStream>,
        failure: Option<HipError>,
        pauses: Vec<(Point, Arc<Barrier>)>,
        observe: impl FnOnce(Result<(), HipError>) -> T + Send + 'static,
    ) -> (Arc<Barrier>, thread::JoinHandle<T>) {
        let parked = gate();
        let entry = parked.clone();
        let stream = stream.clone();
        let waiter = thread::spawn(move || {
            seam::pause_at(Point::Parked, entry);
            for (point, pause) in pauses {
                seam::pause_at(point, pause);
            }
            if let Some(cause) = failure {
                seam::fail_next_wait(cause);
            } else {
                seam::succeed_next_wait();
            }
            observe(stream.synchronize())
        });
        parked.wait();
        (parked, waiter)
    }

    #[test]
    fn empty_second_wait_publishes_first_waiters_batch() {
        for first_raw_fails in [false, true] {
            let stream = Arc::new(HipStream::default_stream_for_test());
            let a = allocation();
            let id = a.id();
            drop(stream.pending.submit([Some(&a)]).unwrap());
            drop(a);
            let raw_error = first_raw_fails.then_some(HipError::Hip {
                code: 700,
                context: "first raw wait",
            });
            let (parked, first) = parked_wait(&stream, raw_error, vec![], move |result| {
                assert_eq!(
                    result,
                    if first_raw_fails {
                        Err(seam::injected_failure())
                    } else {
                        Ok(())
                    }
                );
                assert_eq!(ensure_unretained([Some(id)]), Err(seam::injected_failure()));
                assert_eq!(seam::free_count(id), 0);
            });
            seam::start_recording();
            seam::fail_next_wait(seam::injected_failure());
            assert_eq!(stream.synchronize(), Err(seam::injected_failure()));
            assert_eq!(ensure_unretained([Some(id)]), Err(seam::injected_failure()));
            assert_eq!(seam::free_count(id), 0);
            parked.wait();
            first.join().unwrap();
            assert_eq!(stream.synchronize(), Err(seam::injected_failure()));
            assert_eq!(
                stream.pending.submit([]).err(),
                Some(seam::injected_failure())
            );
            assert_eq!(seam::wait_count(), 1);
        }
    }

    #[test]
    fn failure_orders_concurrent_submission_against_publication() {
        for submit_first in [true, false] {
            let stream = Arc::new(HipStream::default_stream_for_test());
            let [a, b, c] = std::array::from_fn(|_| allocation());
            let ids = [a.id(), b.id(), c.id()];
            drop(stream.pending.submit([Some(&a)]).unwrap());
            let (first_parked, first) = parked_wait(&stream, None, vec![], move |result| {
                assert_eq!(result, Ok(()));
                assert_eq!(seam::free_count(ids[0]), 0);
            });
            drop(stream.pending.submit([Some(&a), Some(&b)]).unwrap());
            drop((a, b));
            let returned = gate();
            let published = gate();
            let (second_parked, second) = parked_wait(
                &stream,
                Some(seam::injected_failure()),
                vec![
                    (Point::Returned, returned.clone()),
                    (Point::Published, published.clone()),
                ],
                move |result| {
                    assert_eq!(result, Err(seam::injected_failure()));
                    for (i, id) in ids.into_iter().enumerate() {
                        let retained = i < 2 || submit_first;
                        assert_eq!(
                            ensure_unretained([Some(id)]),
                            if retained {
                                Err(seam::injected_failure())
                            } else {
                                Ok(())
                            }
                        );
                        assert_eq!(seam::free_count(id), 0);
                    }
                },
            );

            if submit_first {
                let submission = stream.pending.submit([Some(&c)]).unwrap();
                drop(c);
                second_parked.wait();
                returned.wait();
                returned.wait();
                // C is registered before W2 publishes; kernel submission races with publication.
                seam::kernel(&stream, [Some(ids[2])]);
                drop(submission);
                published.wait();
                published.wait();
            } else {
                second_parked.wait();
                returned.wait();
                returned.wait();
                published.wait();
                let attempting = gate();
                let submitter = {
                    let attempting = attempting.clone();
                    let stream = stream.clone();
                    thread::spawn(move || {
                        attempting.wait();
                        let submitted = stream.pending.submit([Some(&c)]).map(|_lock| {
                            seam::kernel(&stream, [Some(c.id())]);
                        });
                        assert_eq!(submitted, Err(seam::injected_failure()));
                        assert!(seam::kernel_operands().is_empty());
                        drop(c);
                        assert_eq!(seam::free_count(ids[2]), 1);
                    })
                };
                attempting.wait();
                published.wait();
                submitter.join().unwrap();
            }
            second.join().unwrap();
            first_parked.wait();
            first.join().unwrap();
        }
    }

    #[test]
    fn out_of_order_success_releases_only_the_matching_batch() {
        let stream = Arc::new(HipStream::default_stream_for_test());
        let [a, b, c] = std::array::from_fn(|_| allocation());
        let ids = [a.id(), b.id(), c.id()];
        drop(stream.pending.submit([Some(&a)]).unwrap());
        let (w1, first) = parked_wait(&stream, None, vec![], move |result| {
            result.unwrap();
            assert_eq!(ids.map(seam::free_count), [1, 0, 0]);
        });
        drop(stream.pending.submit([Some(&a), Some(&b)]).unwrap());
        let (w2, second) = parked_wait(&stream, None, vec![], move |result| {
            result.unwrap();
            assert_eq!(ids.map(seam::free_count), [0, 1, 0]);
        });
        drop(stream.pending.submit([Some(&c)]).unwrap());
        drop((a, b, c));
        assert_eq!(ids.map(seam::free_count), [0; 3]);
        w2.wait();
        second.join().unwrap();
        w1.wait();
        first.join().unwrap();
        assert_eq!(ids.map(seam::free_count), [0; 3]);
        stream.synchronize().unwrap();
        assert_eq!(ids.map(seam::free_count), [0, 0, 1]);
    }

    #[test]
    fn waiter_keeps_handle_and_storage_through_raw_return() {
        for fail in [false, true] {
            let stream = Arc::new(HipStream::default_stream_for_test());
            let weak_stream = Arc::downgrade(&stream);
            let owner = allocation();
            let id = owner.id();
            let weak_storage = Arc::downgrade(&owner);
            drop(stream.pending.submit([Some(&owner)]).unwrap());
            let returned = gate();
            let failure = fail.then(seam::injected_failure);
            let (parked, waiter) = parked_wait(
                &stream,
                failure.clone(),
                vec![(Point::Returned, returned.clone())],
                move |result| {
                    assert_eq!(result, failure.map_or(Ok(()), Err));
                    assert_eq!(seam::free_count(id), usize::from(!fail));
                },
            );
            drop((owner, stream));
            parked.wait();
            returned.wait();
            assert!(weak_stream.upgrade().is_some());
            assert!(weak_storage.upgrade().is_some());
            assert_eq!(ensure_unretained([Some(id)]), Ok(()));
            assert_eq!(seam::free_count(id), 0);
            returned.wait();
            waiter.join().unwrap();
            assert!(weak_stream.upgrade().is_none());
            assert!(weak_storage.upgrade().is_none());
            assert_eq!(
                ensure_unretained([Some(id)]),
                if fail {
                    Err(seam::injected_failure())
                } else {
                    Ok(())
                }
            );
        }
    }

    #[test]
    fn sharing_storage_across_streams_requires_both_waits() {
        for fail_second in [false, true] {
            let first = HipStream::default_stream_for_test();
            let second = HipStream::default_stream_for_test();
            let owner = allocation();
            let id = owner.id();
            drop(first.pending.submit([Some(&owner)]).unwrap());
            drop(second.pending.submit([Some(&owner)]).unwrap());
            drop(owner);
            first.synchronize().unwrap();
            assert_eq!(seam::free_count(id), 0);
            if fail_second {
                seam::fail_next_wait(seam::injected_failure());
            }
            let outcome = second.synchronize();
            assert_eq!(
                outcome,
                if fail_second {
                    Err(seam::injected_failure())
                } else {
                    Ok(())
                }
            );
            assert_eq!(ensure_unretained([Some(id)]), outcome);
            assert_eq!(seam::free_count(id), usize::from(!fail_second));
        }
    }

    #[test]
    fn empty_buffers_add_no_pending_reference() {
        let stream = HipStream::default_stream_for_test();
        let device = DeviceBuffer::<u32>::new(0, DeviceId::default()).unwrap();
        let pinned = PinnedHostBuffer::<u32>::new(0, DeviceId::default()).unwrap();
        drop(
            stream
                .pending
                .submit([device.owner(), pinned.owner()])
                .unwrap(),
        );
        drop(stream);
        assert_eq!(seam::wait_count(), 0);
    }

    fn recoverable() -> HipError {
        HipError::OutOfMemory {
            device_id: DeviceId::default(),
            bytes_requested: 1,
        }
    }

    #[test]
    fn unwind_waits_before_releasing_storage() {
        let stream = HipStream::default_stream_for_test();
        seam::succeed_next_wait();
        let unwind = std::panic::catch_unwind(|| {
            let owner = synthetic(Allocation::PinnedHost(1));
            let _pending = StreamCompletion::new(&stream);
            drop(stream.pending.submit([Some(&owner)]).unwrap());
            panic!("unwind with pending copies");
        });
        assert!(unwind.is_err());
        seam::assert_waited_on(&stream);
        assert!(seam::freed(Allocation::PinnedHost(1)));
    }

    #[test]
    fn failed_iteration_cannot_report_completion_on_retry() {
        let stream = HipStream::default_stream_for_test();
        let id = Allocation::Device {
            device_id: DeviceId::default(),
            address: 1,
        };
        let owner = synthetic(id);
        drop(stream.pending.submit([Some(&owner)]).unwrap());
        let pending = StreamCompletion::new(&stream);
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(pending.wait(), Err(seam::injected_failure()));
        assert_eq!(pending.complete(), Err(seam::injected_failure()));
        std::thread::spawn(move || {
            assert_eq!(ensure_unretained([Some(id)]), Err(seam::injected_failure()));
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
                device_id: DeviceId::new(device_id),
                address: 7,
            })
        };
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(
            {
                let owner = synthetic(device(0).unwrap());
                drop(stream.pending.submit([Some(&owner)]).unwrap());
                StreamCompletion::new(&stream).complete()
            },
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
        let device = DeviceBuffer::<u32>::new(4, DeviceId::default()).expect("device buffer");
        let pinned = PinnedHostBuffer::<u32>::new(4, DeviceId::default()).expect("pinned buffer");
        let allocations = [device.allocation(), pinned.allocation()];
        drop(
            stream
                .pending
                .submit([device.owner(), pinned.owner()])
                .unwrap(),
        );
        StreamCompletion::new(&stream)
            .complete()
            .expect("wait succeeds");
        assert_eq!(ensure_unretained(allocations), Ok(()));
        seam::assert_waited_on(&stream);
        thread::spawn(move || {
            drop((device, pinned));
            for allocation in allocations.into_iter().flatten() {
                assert_eq!(seam::free_count(allocation), 1, "{allocation:?}");
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn test_failed_wait_retains_allocations_and_returns_failure() {
        let _guard = seam::lock_retention_tests();
        let stream = HipStream::new().expect("create stream");
        let device = DeviceBuffer::<u32>::new(4, DeviceId::default()).expect("device buffer");
        let pinned = PinnedHostBuffer::<u32>::new(4, DeviceId::default()).expect("pinned buffer");
        let allocations = [device.allocation(), pinned.allocation()];
        seam::fail_next_wait(seam::injected_failure());
        drop(
            stream
                .pending
                .submit([device.owner(), pinned.owner()])
                .unwrap(),
        );
        let waited = StreamCompletion::new(&stream).complete();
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
        let reported = StreamCompletion::new(&stream).fail(recoverable());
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
        let reported = StreamCompletion::new(&stream).fail(launch.clone());
        assert_eq!(reported, launch);
    }

    #[test]
    fn test_unwind_waits_and_retains_on_failed_wait() {
        let stream = HipStream::default_stream_for_test();
        let owner = allocation();
        let id = owner.id();
        seam::fail_next_wait(seam::injected_failure());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let owner = owner;
            let _completion = StreamCompletion::new(&stream);
            drop(stream.pending.submit([Some(&owner)]).unwrap());
            panic!("unwind with an armed completion");
        }));
        assert!(unwound.is_err());
        seam::assert_waited_on(&stream);
        assert!(!seam::freed(id));
        assert_eq!(ensure_unretained([Some(id)]), Err(seam::injected_failure()));
    }
}
