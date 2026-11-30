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

    /// Creates a new HIP stream on the currently selected device.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if `hipGetDevice` or `hipStreamCreate` fails.
    pub fn new() -> Result<Self, HipError> {
        let device_id = current_device()?;
        let mut raw: *mut c_void = ptr::null_mut();
        // SAFETY: `hip_stream_create` writes a valid hipStream_t handle to
        // `raw` on success and leaves it untouched on failure. We pass a valid
        // out-pointer. The handle is freed once in `Drop`.
        check_hip(
            unsafe { ffi::hip_stream_create(&mut raw) },
            "hipStreamCreate",
        )?;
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
    /// Other streams are not waited on.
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
    /// This reports the whole stream's state. The stream is a blocking stream,
    /// so it implicitly synchronizes with the null stream. While another host
    /// thread has default-stream work pending, the stream can read busy even
    /// after every call that enqueued work on it has completed and returned.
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
            // SAFETY: `self.raw` was created by `hipStreamCreate` in `new` and
            // is destroyed exactly once here (Drop runs once). We ignore the
            // return code — there is no meaningful recovery from a failed
            // stream destroy during teardown.
            unsafe {
                let _ = ffi::hip_stream_destroy(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

// SAFETY: a hipStream_t is an opaque handle managed by the thread-safe HIP
// runtime and is never dereferenced on the host. Moving it across threads is
// sound; all access goes through HIP API calls that synchronize internally.
unsafe impl Send for HipStream {}

// SAFETY: HIP supports concurrent calls on the opaque handle. The mutex
// protects all host-side pending state, and destruction requires exclusivity.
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
pub struct HipStreamPool {
    device_id: i32,
    streams: Vec<HipStream>,
    /// Round-robin cursor; atomic so `&self` acquisition needs no lock.
    next: AtomicUsize,
}

impl HipStreamPool {
    /// Creates a pool of `n` streams on `device_id`, which it selects with
    /// `hipSetDevice` and leaves current.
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
        // Drain first: once `busy` is held, another thread's null-stream work
        // waits on it, and a blocking stream synchronized now would wait too.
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
        // While `busy` is held, null-stream work queued by another thread
        // cannot complete, so a dependency it added to `drained` persists;
        // `drained` reading busy here is the documented all-busy fallback.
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
    fn test_is_idle_queries_fresh_stream() {
        let s = HipStream::new().expect("create stream");
        s.is_idle().expect("query fresh stream is not an error");
    }
}
