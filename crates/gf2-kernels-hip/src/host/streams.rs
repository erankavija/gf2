//! HIP stream RAII wrapper and a fixed-size stream pool: a [`HipStream`] owns
//! one `hipStream_t` and destroys it on drop, and a [`HipStreamPool`] owns `n`
//! streams bound to a device and hands them out by fixed index, round-robin, or
//! oldest-idle acquisition.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::alloc::current_device;
#[cfg(feature = "hip")]
use super::alloc::Owner;
use super::completion::{cleanup_diagnostic, CompletionTarget, Pending, StreamState};
use std::sync::MutexGuard;

use crate::{check_hip, ffi, HipError, HIP_ERROR_NOT_READY};

/// RAII wrapper over a non-default `hipStream_t`.
///
/// A stream owns every allocation its queued work can touch until completion.
/// A failed wait retains every allocation pending on that stream and saves the
/// failure cause. Every later `synchronize` and safe launch on the stream
/// returns that cause without calling HIP.
///
/// Distinct pending allocations accumulate until a wait, and a fatal wait
/// failure retains their storage for the life of the process. When one waiter
/// succeeds while another fails, the failing waiter may retain a batch the
/// successful wait covered; that over-retention is the safe direction.
pub struct HipStream {
    pub(super) pending: StreamState,
    raw: *mut c_void,
    device_id: i32,
}

impl HipStream {
    #[cfg(all(test, feature = "hip"))]
    pub(super) fn default_stream_for_test() -> Self {
        Self {
            pending: StreamState::default(),
            raw: ptr::null_mut(),
            device_id: 0,
        }
    }

    /// Creates a HIP stream with legacy null-stream ordering on the current device.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if `hipGetDevice` or `hipStreamCreate` fails.
    pub fn new() -> Result<Self, HipError> {
        Self::create(ffi::hip_stream_create, "hipStreamCreate")
    }

    /// Creates a HIP stream without implicit ordering with the null stream on
    /// the current device.
    ///
    /// Use independent buffers, or establish an explicit dependency before
    /// either stream consumes data produced by the other. For instance, wait
    /// for the producer on the host before submitting the consumer. Keep any
    /// shared allocation alive until work using it on every stream completes.
    /// A wait or idle query on this stream covers its work and dependencies
    /// only. It gives no completion guarantee for independent null-stream work.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if `hipGetDevice` or
    /// `hipStreamCreateWithFlags` fails.
    pub fn new_non_blocking() -> Result<Self, HipError> {
        Self::create(
            ffi::hip_stream_create_non_blocking,
            "hipStreamCreateWithFlags",
        )
    }

    fn create(
        create: unsafe extern "C" fn(*mut *mut c_void) -> i32,
        context: &'static str,
    ) -> Result<Self, HipError> {
        let device_id = current_device()?;
        let mut raw = ptr::null_mut();
        // SAFETY: both constructors accept a writable out-pointer and return a
        // valid stream handle on success. Drop destroys that handle once.
        check_hip(unsafe { create(&mut raw) }, context)?;
        Ok(Self {
            raw,
            device_id,
            pending: StreamState::default(),
        })
    }

    /// Returns the raw `hipStream_t` handle for passing to kernel-launch FFI.
    ///
    /// The handle is valid for the lifetime of this [`HipStream`]. Callers must
    /// not destroy it; `Drop` owns that.
    pub fn as_raw(&self) -> *mut c_void {
        self.raw
    }

    /// Returns the HIP device selected when this stream was created.
    pub fn device_id(&self) -> i32 {
        self.device_id
    }

    /// Blocks the calling host thread until all work on this stream completes.
    /// This covers work ordered before this stream's work, including implicit
    /// null-stream dependencies for streams created by [`Self::new`]. Use
    /// [`super::synchronize_device`] to wait for all work on the current device.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if `hipStreamSynchronize` fails. After a wait
    /// fails, later calls return the saved cause without calling HIP.
    pub fn synchronize(&self) -> Result<(), HipError> {
        CompletionTarget::Explicit(self).wait(|_| {})
    }

    #[cfg(feature = "hip")]
    pub(crate) fn submit<'a>(
        &self,
        operands: impl IntoIterator<Item = Option<&'a Owner>, IntoIter: Clone>,
    ) -> Result<MutexGuard<'_, Pending>, HipError> {
        self.pending.submit(operands)
    }

    pub(crate) fn admit(&self) -> Result<MutexGuard<'_, Pending>, HipError> {
        self.pending.admit()
    }

    pub(super) fn raw_wait(&self) -> Result<(), HipError> {
        #[cfg(all(test, feature = "hip"))]
        if let Some(result) = super::completion::seam::on_wait(self) {
            return result;
        }
        // SAFETY: `self.raw` is a valid stream handle for our lifetime.
        check_hip(
            unsafe { ffi::hip_stream_synchronize(self.raw) },
            "hipStreamSynchronize",
        )
    }

    /// Returns `true` if the stream has no pending work (`hipStreamQuery`
    /// reports `hipSuccess`), `false` if work is still in flight
    /// (`hipErrorNotReady`).
    ///
    /// Streams created by [`Self::new`] can report busy because of implicit
    /// null-stream dependencies. A stream created by [`Self::new_non_blocking`]
    /// can report idle while independent null-stream work is still in flight.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] for a query failure other than
    /// `hipErrorNotReady`.
    pub fn is_idle(&self) -> Result<bool, HipError> {
        // SAFETY: `self.raw` is a valid stream handle for our lifetime.
        let code = unsafe { ffi::hip_stream_query(self.raw) };
        match code {
            0 => Ok(true),                    // hipSuccess
            HIP_ERROR_NOT_READY => Ok(false), // hipErrorNotReady
            _ => Err(HipError::Hip {
                code,
                context: "hipStreamQuery",
            }),
        }
    }
}

impl Drop for HipStream {
    fn drop(&mut self) {
        if self.pending.needs_teardown_wait() {
            let _ = CompletionTarget::Explicit(self).wait(cleanup_diagnostic);
        }
        if !self.raw.is_null() {
            // SAFETY: either constructor returns an owned HIP stream handle.
            // Drop destroys it exactly once. We ignore the
            // return code — there is no meaningful recovery from a failed
            // stream destroy during teardown.
            unsafe {
                let _ = ffi::hip_stream_destroy(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

// SAFETY: a hipStream_t is an opaque handle never dereferenced on the host.
// `Send` transfers ownership: after a move, every call on the stream,
// including hipStreamDestroy in `Drop`, runs on the receiving thread. The only
// vendor thread-safety statement is for hipStreamQuery, which the HIP 7.17.0
// stream management reference (same text in the 7.16.0 runtime API header)
// calls thread-safe. For kernel launches, hipMemcpyAsync, hipEventRecord,
// hipLaunchHostFunc (test-only), hipStreamSynchronize and hipStreamDestroy
// the claim rests on indirect vendor statements only:
// hipStreamSynchronize's note that the stream is associated with its device
// (no hipSetDevice needed), and the hipStreamQuery text treating other host
// threads sending work to a stream as supported. No test transfers ownership
// of a real stream to another thread or destroys one there: the
// concurrent-waiter tests in `crates/gf2-kernels-hip/src/host/completion.rs`
// move `Arc<HipStream>` clones into spawned threads, but their test stream's
// handle is null and the raw wait is stubbed, so they exercise only host-side
// pending state and completion bookkeeping, and `Drop` skips
// hipStreamDestroy. Cross-thread use of borrowed real streams is the `Sync`
// evidence below. No vendor guarantee covers concurrent waits on one stream.
//
// Callers rely on ownership transfer today only in those tests. No workspace
// production path moves a stream or its pool to another thread; shared access
// from several threads is the `Sync` claim below. Open question:
// @/issue/9c7e6369.
unsafe impl Send for HipStream {}

// SAFETY: the vendor guarantee is limited to hipStreamQuery, which the HIP
// 7.17.0 reference (same text in 7.16.0) calls thread-safe. Every other call
// on a shared stream (kernel launches, hipMemcpyAsync, hipEventRecord,
// hipStreamSynchronize, and hipLaunchHostFunc, which only a single-threaded
// test calls) rests on the indirect statements named for `Send`. For
// hipMemcpyAsync, kernel launches and hipStreamSynchronize it also rests on
// tests that use a real stream from a thread other than its creator, one
// thread at a time; hipEventRecord and hipLaunchHostFunc have no such test.
// The gf2-sim hybrid-scheduler tests (`hybrid_two_run_byte_identical`,
// `hybrid_drain_resume_smoke`, `hybrid_partial_point_restore`, and the ignored
// `hybrid_gpu_cpu_overlap_exceeds_50pct` and `hybrid_resume_parity_*`) create
// streams on the calling thread and make hipMemcpyAsync, kernel launches and
// hipStreamSynchronize on them from rayon workers. No test makes these calls
// concurrently on one real stream. The concurrent-waiter tests,
// e.g. `empty_second_wait_publishes_first_waiters_batch` and
// `failure_orders_concurrent_submission_against_publication`, share one
// `Arc<HipStream>` across threads with a null handle and a stubbed raw wait:
// they exercise the mutex-protected host-side pending state and completion
// bookkeeping, not HIP. No vendor guarantee covers concurrent waits on one
// stream. The mutex protects all host-side pending state, and destruction
// requires exclusivity.
//
// Callers rely on this today where another thread reaches a `&HipStream`: the
// gf2-sim hybrid scheduler sizes its pool to its worker count and lends worker
// `i` stream `i` (`pool.get(i % n_streams)`) on a rayon thread, which uses it
// through the launch paths (`submit`/`admit`) and `synchronize`;
// `HipEvent::record` takes a shared `&HipStream` and calls hipEventRecord
// outside those paths, so threads with their own events can reach one stream;
// `HipStreamPool::acquire` and `acquire_idle` under concurrent callers use
// `is_idle` and the same paths; and the completion tests. Open question: @/issue/9c7e6369.
unsafe impl Sync for HipStream {}

/// A fixed-size pool of [`HipStream`]s bound to a single device.
///
/// Streams are handed out by fixed index ([`get`](HipStreamPool::get)),
/// round-robin ([`acquire`](HipStreamPool::acquire)), or oldest-idle
/// ([`acquire_idle`](HipStreamPool::acquire_idle)); each returns a borrow tied
/// to the pool.
///
/// # Thread safety
///
/// `HipStreamPool` is [`Send`] and [`Sync`], so one pool is shared by
/// reference across worker threads. Worker `i` calling
/// [`get(i % len)`](HipStreamPool::get) is bound to one stream regardless of
/// scheduling; the [`acquire`](HipStreamPool::acquire) cursor advances in call
/// order, which is scheduler-dependent under concurrent callers.
///
/// The `Sync` claim on [`HipStream`] rests on the HIP reference for
/// `hipStreamQuery` and on indirect vendor statements for other calls; no
/// vendor guarantee covers concurrent waits on one stream (@/issue/9c7e6369).
pub struct HipStreamPool {
    device_id: i32,
    streams: Vec<HipStream>,
    /// Round-robin cursor; atomic so `&self` acquisition needs no lock.
    next: AtomicUsize,
}

impl HipStreamPool {
    /// Creates a pool of `n` streams with legacy null-stream ordering on
    /// `device_id`, which it selects with `hipSetDevice` and leaves current.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if `hipSetDevice` or any `hipStreamCreate`
    /// fails; streams created before the failure are destroyed.
    ///
    /// # Panics
    ///
    /// Panics if `n == 0`.
    pub fn new(device_id: i32, n: usize) -> Result<Self, HipError> {
        assert!(n > 0, "HipStreamPool::new: n must be non-zero");
        // SAFETY: `hip_set_device` only takes a device index; the runtime
        // validates it and returns an error code we check.
        check_hip(unsafe { ffi::hip_set_device(device_id) }, "hipSetDevice")?;
        let mut streams = Vec::with_capacity(n);
        for _ in 0..n {
            streams.push(HipStream::new()?);
        }
        Ok(Self {
            device_id,
            streams,
            next: AtomicUsize::new(0),
        })
    }

    /// Returns the device this pool's streams are bound to.
    pub fn device_id(&self) -> i32 {
        self.device_id
    }

    /// Returns the number of streams in the pool.
    pub fn len(&self) -> usize {
        self.streams.len()
    }

    /// Returns `true` if the pool has no streams. Always `false` for a pool
    /// built by [`HipStreamPool::new`] (which rejects `n == 0`).
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    /// Acquires the next stream by round-robin.
    ///
    /// An atomic cursor advances modulo the pool size per call. Under
    /// concurrent callers the call order is scheduler-dependent; use
    /// [`get`](Self::get) for a fixed worker-to-stream binding.
    pub fn acquire(&self) -> &HipStream {
        let idx = self.next.fetch_add(1, Ordering::Relaxed) % self.streams.len();
        &self.streams[idx]
    }

    /// Returns the stream at index `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx >= self.len()`.
    pub fn get(&self, idx: usize) -> &HipStream {
        &self.streams[idx]
    }

    /// Acquires the oldest idle stream, falling back to round-robin.
    ///
    /// Probes streams in round-robin order and returns the first that
    /// `hipStreamQuery` reports idle. If every stream is busy, the stream at
    /// the round-robin cursor is returned.
    ///
    /// # Errors
    ///
    /// Returns the first non-`hipErrorNotReady` [`HipError`] reported by
    /// `hipStreamQuery` while probing.
    ///
    /// # Complexity
    ///
    /// O(`n`) stream queries in the worst case.
    pub fn acquire_idle(&self) -> Result<&HipStream, HipError> {
        let n = self.streams.len();
        let start = self.next.fetch_add(1, Ordering::Relaxed) % n;
        for offset in 0..n {
            let idx = (start + offset) % n;
            match self.streams[idx].is_idle() {
                Ok(true) => return Ok(&self.streams[idx]),
                Ok(false) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(&self.streams[start])
    }

    /// Synchronizes every stream in the pool.
    ///
    /// # Errors
    ///
    /// Returns the first [`HipError`] encountered; later streams are not
    /// synchronized.
    pub fn synchronize_all(&self) -> Result<(), HipError> {
        for s in &self.streams {
            s.synchronize()?;
        }
        Ok(())
    }
}

/// Compile-time check of the [`HipStreamPool`] / [`HipStream`] `Send + Sync`
/// contract.
#[cfg(test)]
mod sync_contract {
    use super::*;

    const fn _assert_send<T: Send>() {}
    const fn _assert_sync<T: Sync>() {}

    const _: () = {
        _assert_send::<HipStream>();
        _assert_sync::<HipStream>();
        _assert_send::<HipStreamPool>();
        _assert_sync::<HipStreamPool>();
    };
}

#[cfg(all(test, feature = "hip"))]
mod tests {
    use super::*;

    #[test]
    fn teardown_settles_a_batch_left_parked_by_unwind() {
        use crate::host::alloc::Storage;
        use crate::host::completion::{ensure_unretained, seam, Allocation};

        for fail in [false, true] {
            let stream = HipStream::default_stream_for_test();
            let id = Allocation::PinnedHost(if fail { 17 } else { 16 });
            let owner = Storage::synthetic(id);
            drop(stream.submit([Some(&owner)]).unwrap());
            drop(owner);
            let unwound = std::panic::catch_unwind(|| {
                stream
                    .pending
                    .wait(|| panic!("unwind while parked"), |_| {})
            });
            assert!(unwound.is_err());
            assert_eq!(seam::free_count(id), 0);
            seam::start_recording();
            if fail {
                seam::fail_next_wait(seam::injected_failure());
            }
            drop(stream);
            assert_eq!(seam::wait_count(), 1);
            assert_eq!(seam::free_count(id), usize::from(!fail));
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
    fn test_acquire_round_robin_order() {
        let pool = HipStreamPool::new(0, 3).expect("create 3-stream pool");
        let a = pool.acquire().as_raw();
        let b = pool.acquire().as_raw();
        let c = pool.acquire().as_raw();
        let d = pool.acquire().as_raw();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_eq!(a, d, "round-robin must wrap after n acquisitions");
    }

    #[test]
    fn test_acquire_idle_prefers_a_drained_stream_over_a_busy_one() {
        use std::sync::mpsc::{channel, Receiver};

        // SAFETY: the declaration matches `hipLaunchHostFunc` in
        // hip/hip_runtime_api.h; the HIP runtime this crate links exports it.
        unsafe extern "C" {
            fn hipLaunchHostFunc(
                stream: *mut c_void,
                callback: extern "C" fn(*mut c_void),
                data: *mut c_void,
            ) -> i32;
        }
        extern "C" fn hold(data: *mut c_void) {
            // SAFETY: `data` is the boxed receiver below, alive until the
            // stream has drained past this callback.
            let release = unsafe { &*data.cast::<Receiver<()>>() };
            let _ = release.recv();
        }

        let pool = HipStreamPool::new(0, 2).expect("create 2-stream pool");
        let (busy, drained) = (pool.get(0), pool.get(1));
        drained.synchronize().expect("drain");
        let (release, held) = channel::<()>();
        let held = Box::into_raw(Box::new(held));
        // SAFETY: `busy` is a live stream handle and `held` outlives the
        // callback, which returns once `release` sends or drops.
        let status = unsafe { hipLaunchHostFunc(busy.as_raw(), hold, held.cast()) };
        assert_eq!(status, 0, "hipLaunchHostFunc");
        // The first acquisition of a fresh pool starts its probe at stream 0,
        // the held one, so round-robin alone would return the busy stream.
        let picked_drained = std::ptr::eq(
            pool.acquire_idle()
                .expect("idle acquisition must not error"),
            drained,
        );
        let still_busy = !busy.is_idle().expect("query held stream");
        // If both streams report busy, acquisition falls back to stream 0.
        let drained_busy = !drained.is_idle().expect("query drained stream");
        release.send(()).expect("release the held stream");
        busy.synchronize().expect("drain held stream");
        // SAFETY: the callback has returned; nothing else references `held`.
        drop(unsafe { Box::from_raw(held) });
        assert!(still_busy, "the host callback holds the stream");
        assert!(
            picked_drained || drained_busy,
            "a drained stream must be preferred over a busy one"
        );
    }

    #[test]
    fn test_stream_constructors_and_pool_flags() {
        // SAFETY: this test declaration matches the HIP runtime header.
        unsafe extern "C" {
            fn hipStreamGetFlags(stream: *mut c_void, flags: *mut u32) -> i32;
        }

        let pool = HipStreamPool::new(0, 1).unwrap();
        let blocking = HipStream::new().unwrap();
        let non_blocking = HipStream::new_non_blocking().unwrap();
        for (stream, expected) in [(pool.get(0), 0), (&blocking, 0), (&non_blocking, 1)] {
            assert_eq!(stream.device_id(), pool.device_id());
            let mut flags = u32::MAX;
            // SAFETY: the stream is live and flags is a writable out-parameter.
            let status = unsafe { hipStreamGetFlags(stream.as_raw(), &mut flags) };
            check_hip(status, "hipStreamGetFlags").unwrap();
            assert_eq!(flags, expected);
        }
    }

    #[test]
    fn test_is_idle_queries_fresh_stream() {
        let s = HipStream::new().expect("create stream");
        s.is_idle().expect("query fresh stream is not an error");
    }
}
