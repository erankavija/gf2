//! Safe host wrappers for the device ChaCha20 + Box-Muller AWGN kernel
//! (`hip/chacha20_awgn.hip`). [`chacha20_key_from_seed`] derives the device
//! ChaCha20 key from a `u64` seed. [`GpuChaChaAwgn::noise_samples`] runs on the
//! default stream with synchronous transfers.
//! [`GpuChaChaAwgn::noise_samples_into_on_stream`] orders the launch and the
//! read-back on a caller-owned [`HipStream`], staging the read-back through
//! pinned memory because a synchronous `hipMemcpy` executes on the NULL stream
//! and serializes against every other blocking stream on the device.
//! `test_noise_on_stream_matches_default_stream` checks that both paths return
//! bit-identical samples.

use std::ffi::c_void;

use crate::host::completion::{self, StreamCompletion};
use crate::host::{DeviceBuffer, HipStream, PinnedHostBuffer};
use crate::{check_hip, ffi, HipError};

/// Derives the 8-word ChaCha20 key by the PCG32 seed expansion of
/// `SeedableRng::seed_from_u64` in `@/citation/RandCore2025`.
///
/// A PCG32 generator advanced from `seed` emits eight `u32` words through the
/// PCG-XSH-RR output function. `key[i]` is the little-endian `u32` at byte
/// offset `4*i` of the 32-byte seed.
#[must_use]
pub fn chacha20_key_from_seed(seed: u64) -> [u32; 8] {
    // PCG32 constants of `seed_from_u64` in `@/citation/RandCore2025`.
    const MUL: u64 = 6364136223846793005;
    const INC: u64 = 11634580027462260723;

    let mut state = seed;
    let mut key = [0u32; 8];
    for slot in key.iter_mut() {
        state = state.wrapping_mul(MUL).wrapping_add(INC);
        let s = state;
        let xorshifted = (((s >> 18) ^ s) >> 27) as u32;
        let rot = (s >> 59) as u32;
        *slot = xorshifted.rotate_right(rot);
    }
    key
}

/// Pinned host staging for [`GpuChaChaAwgn::noise_samples_into_on_stream`],
/// sized for one generator's `capacity` and `Send`-only: one per worker thread.
///
/// A call whose stream wait fails keeps the staging allocated for the life of
/// the process; every later call with this scratch returns that failure.
pub struct AwgnStreamScratch {
    out: PinnedHostBuffer<u32>,
    capacity: usize,
}

impl AwgnStreamScratch {
    /// The `capacity` (4-byte lanes) of the [`GpuChaChaAwgn`] this scratch was
    /// sized for.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

/// A reusable device-side ChaCha20 + Box-Muller AWGN noise generator.
///
/// Holds the device-resident ChaCha key and a reusable output buffer.
/// [`raw_words`](Self::raw_words) emits the raw ChaCha 32-bit word stream from
/// an absolute word position; [`noise_samples`](Self::noise_samples) emits
/// Box-Muller standard-normal f32 samples.
pub struct GpuChaChaAwgn {
    d_key: DeviceBuffer<u32>,
    /// Output scratch (`u32` lanes); reinterpreted as `f32` for the noise
    /// kernel since both are 4 bytes wide with identical layout.
    d_out: DeviceBuffer<u32>,
    device_id: i32,
    capacity: usize,
}

impl GpuChaChaAwgn {
    /// Builds a generator for `seed` on `device_id`, with an output buffer of
    /// `capacity` 4-byte lanes: the maximum words or samples per call.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] if device allocation or the key upload fails (an
    /// OOM is [`HipError::OutOfMemory`]).
    ///
    /// # Complexity
    ///
    /// O(`capacity`) device memory.
    pub fn new(seed: u64, device_id: i32, capacity: usize) -> Result<Self, HipError> {
        let key = chacha20_key_from_seed(seed);
        let d_key = DeviceBuffer::<u32>::new(8, device_id)?;
        d_key.copy_from_host(&key)?;
        let d_out = DeviceBuffer::<u32>::new(capacity, device_id)?;
        Ok(Self {
            d_key,
            d_out,
            device_id,
            capacity,
        })
    }

    /// The device this generator's buffers are bound to.
    #[must_use]
    pub fn device_id(&self) -> i32 {
        self.device_id
    }

    /// The maximum words / samples a single call may request.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Emits `n_words` raw ChaCha20 32-bit words starting at absolute stream
    /// position `base_word_pos`.
    ///
    /// `gf2-sim`'s `test_gpu_chacha_raw_words_full_range_byte_identical`
    /// compares the words with a host `ChaCha20Rng::seed_from_u64(seed)`
    /// positioned by `set_word_pos(base_word_pos)`.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] on kernel launch, synchronization, or D2H failure.
    /// A failed device wait retains pending default-stream storage for the life of the
    /// process. Later default-stream submissions and device waits on that device return
    /// the saved cause.
    ///
    /// # Panics
    ///
    /// Panics if `n_words > capacity` or `base_word_pos` exceeds `u64`.
    pub fn raw_words(&self, base_word_pos: u128, n_words: usize) -> Result<Vec<u32>, HipError> {
        completion::ensure_unretained([self.d_out.allocation()])?;
        assert!(
            n_words <= self.capacity,
            "GpuChaChaAwgn::raw_words: n_words {n_words} > capacity {}",
            self.capacity
        );
        if n_words == 0 {
            return Ok(Vec::new());
        }
        let base = u64::try_from(base_word_pos)
            .expect("base_word_pos exceeds u64 (frame index far beyond any practical run)");
        let device = crate::host::DefaultStream::select(self.device_id)?;
        device.run([self.d_key.owner(), self.d_out.owner()], || {
            // SAFETY: `d_key` holds the uploaded 8-word key; `d_out` is sized for
            // `capacity >= n_words` u32 lanes (asserted). The kernel reads the key
            // and writes exactly `n_words` words; the FFI returns hipGetLastError.
            check_hip(
                unsafe {
                    ffi::launch_chacha20_words(
                        self.d_key.as_ptr() as *const u32,
                        base,
                        self.d_out.as_mut_ptr() as *mut u32,
                        n_words as i32,
                        std::ptr::null_mut(),
                    )
                },
                "launch_chacha20_words",
            )
        })?;
        let mut out = vec![0u32; n_words];
        self.d_out_to_host_u32(&mut out)?;
        Ok(out)
    }

    /// Emits `n_samples` Box-Muller standard-normal `N(0, 1)` f32 samples.
    /// Sample `s` consumes the 4 ChaCha words at `base_word_pos + 4*s`.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] on kernel launch, synchronization, or D2H failure.
    /// A failed device wait retains pending default-stream storage for the life of the
    /// process. Later default-stream submissions and device waits on that device return
    /// the saved cause.
    ///
    /// # Panics
    ///
    /// Panics if `n_samples > capacity` or `base_word_pos` exceeds `u64`.
    pub fn noise_samples(
        &self,
        base_word_pos: u128,
        n_samples: usize,
    ) -> Result<Vec<f32>, HipError> {
        completion::ensure_unretained([self.d_out.allocation()])?;
        let mut out = vec![0.0f32; n_samples];
        self.fill_noise_samples(base_word_pos, &mut out)?;
        Ok(out)
    }

    /// [`noise_samples`](Self::noise_samples) into a caller-provided buffer of
    /// `out.len()` samples.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] on kernel launch, synchronization, or D2H failure.
    /// A failed device wait retains pending default-stream storage for the life of the
    /// process. Later default-stream submissions and device waits on that device return
    /// the saved cause.
    ///
    /// # Panics
    ///
    /// Panics if `out.len() > capacity` or `base_word_pos` exceeds `u64`.
    pub fn noise_samples_into(&self, base_word_pos: u128, out: &mut [f32]) -> Result<(), HipError> {
        completion::ensure_unretained([self.d_out.allocation()])?;
        self.fill_noise_samples(base_word_pos, out)
    }

    fn fill_noise_samples(&self, base_word_pos: u128, out: &mut [f32]) -> Result<(), HipError> {
        if out.is_empty() {
            return Ok(());
        }
        let base = self.noise_position(base_word_pos, out.len());
        let device = crate::host::DefaultStream::select(self.device_id)?;
        device.run([self.d_key.owner(), self.d_out.owner()], || {
            self.launch_noise_samples(base, out.len(), None)
        })?;
        self.d_out_to_host_f32(out)?;
        Ok(())
    }

    /// D2H copy of the leading `dst.len()` u32 output lanes.
    fn d_out_to_host_u32(&self, dst: &mut [u32]) -> Result<(), HipError> {
        self.copy_out::<u32>(dst.as_mut_ptr().cast::<c_void>(), dst.len())
    }

    /// D2H copy of the leading `dst.len()` lanes reinterpreted as f32.
    fn d_out_to_host_f32(&self, dst: &mut [f32]) -> Result<(), HipError> {
        self.copy_out::<f32>(dst.as_mut_ptr().cast::<c_void>(), dst.len())
    }

    /// D2H of `len` 4-byte lanes from `d_out` into `dst_ptr`; `T` is `u32` or
    /// `f32`.
    fn copy_out<T>(&self, dst_ptr: *mut c_void, len: usize) -> Result<(), HipError> {
        completion::ensure_unretained([self.d_out.allocation()])?;
        debug_assert!(len <= self.d_out.len());
        let bytes = len * std::mem::size_of::<T>();
        // SAFETY: `d_out` holds at least `len` 4-byte lanes (debug-asserted);
        // `dst_ptr` is a valid host buffer of `len` `T`s supplied by the caller.
        // We copy exactly `bytes` D→H.
        check_hip(
            unsafe { ffi::hip_memcpy_d2h(dst_ptr, self.d_out.as_ptr(), bytes) },
            "hipMemcpy D2H",
        )
    }

    /// Allocates the pinned host staging
    /// [`noise_samples_into_on_stream`](Self::noise_samples_into_on_stream)
    /// requires.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] if the pinned allocation fails (an OOM is
    /// [`HipError::OutOfMemory`]).
    ///
    /// # Complexity
    ///
    /// O(`capacity`) pinned host memory.
    pub fn new_stream_scratch(&self) -> Result<AwgnStreamScratch, HipError> {
        Ok(AwgnStreamScratch {
            out: PinnedHostBuffer::new(self.capacity, self.device_id)?,
            capacity: self.capacity,
        })
    }

    /// Like [`noise_samples_into`](Self::noise_samples_into), with the kernel
    /// launch and the D2H read-back enqueued on the caller-owned `stream` and
    /// completion awaited with [`HipStream::synchronize`] before it returns.
    /// `scratch` comes from [`new_stream_scratch`](Self::new_stream_scratch).
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] on kernel launch, stream synchronization, or D2H
    /// failure. If a prior wait on `stream` failed, this call returns its saved
    /// cause without calling HIP.
    ///
    /// # Panics
    ///
    /// Panics if `out.len() > capacity`, if `base_word_pos` exceeds `u64`, or
    /// if `scratch` was sized for a different generator.
    pub fn noise_samples_into_on_stream(
        &self,
        base_word_pos: u128,
        out: &mut [f32],
        stream: &HipStream,
        scratch: &mut AwgnStreamScratch,
    ) -> Result<(), HipError> {
        let pending;
        let mut submission = stream.admit()?;
        let owners = [self.d_key.owner(), self.d_out.owner(), scratch.out.owner()];
        completion::check_owners(owners)?;
        assert_eq!(
            scratch.capacity, self.capacity,
            "AwgnStreamScratch capacity {} does not match generator capacity {}",
            scratch.capacity, self.capacity
        );
        let n_samples = out.len();
        if n_samples == 0 {
            return Ok(());
        }
        let base = self.noise_position(base_word_pos, n_samples);
        submission.register(owners);
        pending = StreamCompletion::new(stream);
        let enqueued = self
            .launch_noise_samples(base, n_samples, Some(stream))
            .and_then(|()| {
                // SAFETY: the stream owns both endpoints and scratch is first read
                // after pending confirms completion.
                unsafe { self.d_out.copy_to_pinned_async(&mut scratch.out, stream) }
            });
        drop(submission);
        pending.finish(enqueued)?;
        // The device lanes are IEEE-754 f32 bit patterns stored in raw 4-byte
        // lanes; `from_bits` is the exact, bit-preserving reinterpretation.
        for (dst, &bits) in out.iter_mut().zip(scratch.out.as_slice()) {
            *dst = f32::from_bits(bits);
        }
        Ok(())
    }

    /// Enqueues a kernel that reads the generator's device key and writes
    /// `n_samples` lanes of its device output. The kernel can still be running
    /// when this call returns. The stream keeps both allocations alive if the
    /// generator drops. Wait on the stream before reusing the output on another stream.
    ///
    /// # Errors
    ///
    /// Returns the launch error or the recorded wait failure for this stream
    /// or the generator's buffers.
    ///
    /// # Panics
    ///
    /// Panics if `n_samples > capacity` or `base_word_pos` exceeds `u64`.
    pub fn enqueue_noise_samples(
        &self,
        base_word_pos: u128,
        n_samples: usize,
        stream: &HipStream,
    ) -> Result<(), HipError> {
        let pending;
        let mut submission = stream.admit()?;
        let owners = [self.d_key.owner(), self.d_out.owner()];
        completion::check_owners(owners)?;
        if n_samples == 0 {
            return Ok(());
        }
        let base = self.noise_position(base_word_pos, n_samples);
        submission.register(owners);
        pending = StreamCompletion::new(stream);
        let launched = self.launch_noise_samples(base, n_samples, Some(stream));
        drop(submission);
        match launched {
            Ok(()) => {
                pending.disarm();
                Ok(())
            }
            Err(cause) => Err(pending.fail(cause)),
        }
    }

    fn noise_position(&self, base_word_pos: u128, n_samples: usize) -> u64 {
        assert!(
            n_samples <= self.capacity,
            "GpuChaChaAwgn: n_samples {n_samples} > capacity {}",
            self.capacity
        );
        u64::try_from(base_word_pos)
            .expect("base_word_pos exceeds u64 (frame index far beyond any practical run)")
    }

    fn launch_noise_samples(
        &self,
        base: u64,
        n_samples: usize,
        stream: Option<&HipStream>,
    ) -> Result<(), HipError> {
        #[cfg(all(test, feature = "hip"))]
        if let Some(stream) = stream {
            completion::seam::kernel(stream, [self.d_key.allocation(), self.d_out.allocation()]);
        }
        // SAFETY: d_key holds eight key words and d_out has capacity for the
        // requested f32 lanes. A live stream or the null default stream orders the launch.
        check_hip(
            unsafe {
                ffi::launch_chacha20_awgn(
                    self.d_key.as_ptr() as *const u32,
                    base,
                    self.d_out.as_mut_ptr() as *mut f32,
                    n_samples as i32,
                    stream.map_or(std::ptr::null_mut(), HipStream::as_raw),
                )
            },
            "launch_chacha20_awgn",
        )
    }
}

// `GpuChaChaAwgn` is `Send` by auto-derive; this assertion keeps it so.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<GpuChaChaAwgn>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore as _;
    use rand::SeedableRng as _;
    use rand_chacha::ChaCha20Rng;

    #[cfg(feature = "hip")]
    #[test]
    fn default_words_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_chacha20_words", 2, 0, || {
            let gen = GpuChaChaAwgn::new(42, 0, 1)?;
            gen.raw_words(0, 1)
        });
    }

    #[cfg(feature = "hip")]
    #[test]
    fn default_noise_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_chacha20_awgn", 2, 0, || {
            let gen = GpuChaChaAwgn::new(42, 0, 1)?;
            gen.noise_samples(0, 1)
        });
    }

    #[cfg(feature = "hip")]
    #[test]
    fn default_noise_into_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_chacha20_awgn", 2, 0, || {
            let gen = GpuChaChaAwgn::new(42, 0, 1)?;
            gen.noise_samples_into(0, &mut [0.0])
        });
    }

    #[test]
    fn test_key_derivation_is_deterministic_and_seed_sensitive() {
        assert_eq!(chacha20_key_from_seed(7), chacha20_key_from_seed(7));
        assert_ne!(chacha20_key_from_seed(7), chacha20_key_from_seed(8));
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_noise_on_stream_matches_default_stream() {
        let capacity = 256usize;
        let gen = GpuChaChaAwgn::new(42, 0, capacity).expect("build generator");
        let stream = HipStream::new().expect("create stream");
        let mut scratch = gen.new_stream_scratch().expect("pinned staging");
        assert_eq!(scratch.capacity(), capacity);

        // Several base positions, including a block-unaligned-frame-style
        // offset, and a partial-capacity request.
        for &(base, n) in &[(0u128, capacity), (16, capacity), (1 << 20, 100)] {
            let default = gen.noise_samples(base, n).expect("default-stream noise");
            let mut streamed = vec![0.0f32; n];
            gen.noise_samples_into_on_stream(base, &mut streamed, &stream, &mut scratch)
                .expect("stream-ordered noise");
            for (s, (d, st)) in default.iter().zip(streamed.iter()).enumerate() {
                assert_eq!(
                    d.to_bits(),
                    st.to_bits(),
                    "sample {s} at base {base} differs: default={d} stream={st}"
                );
            }
        }
    }

    #[cfg(feature = "hip")]
    #[test]
    fn noise_buffers_complete_on_blocking_and_non_blocking_streams() {
        use crate::host::completion::seam;

        const SAMPLES: usize = 64;
        let blocking = HipStream::new().unwrap();
        let device = blocking.device_id();
        let non_blocking = HipStream::new_non_blocking().unwrap();
        let blocking_gen = GpuChaChaAwgn::new(42, device, SAMPLES).unwrap();
        let non_blocking_gen = GpuChaChaAwgn::new(43, device, SAMPLES).unwrap();
        let cases = [
            (&blocking, blocking_gen, 42, 16),
            (&non_blocking, non_blocking_gen, 43, 32),
        ];
        let expected = cases.each_ref().map(|(_, _, seed, base)| {
            GpuChaChaAwgn::new(*seed, device, SAMPLES)
                .unwrap()
                .noise_samples(*base, SAMPLES)
                .unwrap()
        });
        seam::start_recording();
        for (stream, generator, _, base) in &cases {
            generator
                .enqueue_noise_samples(*base, SAMPLES, stream)
                .unwrap();
        }
        for ((stream, generator, _, _), expected) in cases.into_iter().zip(expected) {
            // Complete the producer before a streamless copy consumes its output.
            stream.synchronize().unwrap();
            assert!(stream.is_idle().unwrap());
            let mut actual = [0; SAMPLES];
            generator.d_out.copy_to_host(&mut actual).unwrap();
            assert!(actual
                .into_iter()
                .eq(expected.into_iter().map(f32::to_bits)));
            let allocations = [generator.d_key.allocation(), generator.d_out.allocation()];
            drop(generator);
            for allocation in allocations.into_iter().flatten() {
                assert_eq!(seam::free_count(allocation), 1);
            }
        }
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_noise_on_stream_returns_after_its_work_completes() {
        let gen = GpuChaChaAwgn::new(42, 0, 1 << 16).expect("build generator");
        let stream = HipStream::new().expect("create stream");
        let mut scratch = gen.new_stream_scratch().expect("pinned staging");
        let mut out = vec![0.0f32; 1 << 16];
        gen.noise_samples_into_on_stream(0, &mut out, &stream, &mut scratch)
            .expect("stream-ordered noise");
        crate::host::completion::seam::assert_waited_on(&stream);
    }

    #[cfg(feature = "hip")]
    #[test]
    fn noise_on_stream_unwind_after_copy_waits_before_free() {
        use crate::host::completion::seam;

        let stream = &HipStream::new().unwrap();
        let gen = GpuChaChaAwgn::new(42, 0, 1).unwrap();
        let mut scratch = gen.new_stream_scratch().unwrap();
        let allocations = [
            gen.d_key.allocation(),
            gen.d_out.allocation(),
            scratch.out.allocation(),
        ];
        seam::panic_after_copy();
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            gen.noise_samples_into_on_stream(0, &mut [0.0], stream, &mut scratch)
        }));
        let panic = unwind.expect_err("copy seam must unwind through the entry point");
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"injected panic after copy")
        );
        seam::assert_completed_copies();
        seam::assert_waited_on(stream);
        for allocation in allocations.into_iter().flatten() {
            assert_eq!(seam::free_count(allocation), 1);
        }
    }

    #[cfg(feature = "hip")]
    #[test]
    fn noise_on_stream_returns_fatal_enqueue_error_then_wait_error_on_reuse() {
        use crate::host::completion::seam;

        let _guard = seam::lock_retention_tests();
        let stream = HipStream::new().unwrap();
        let gen = GpuChaChaAwgn::new(42, 0, 1).unwrap();
        let mut scratch = gen.new_stream_scratch().unwrap();
        let enqueue = HipError::Hip {
            code: 98,
            context: "injected enqueue failure",
        };
        seam::fail_after_copy(enqueue.clone());
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(
            gen.noise_samples_into_on_stream(0, &mut [0.0], &stream, &mut scratch),
            Err(enqueue)
        );
        assert_eq!(
            gen.noise_samples_into_on_stream(0, &mut [0.0], &stream, &mut scratch),
            Err(seam::injected_failure())
        );
        drop((gen, scratch));
        seam::assert_operands_retained();
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_noise_on_stream_failed_wait_retains_buffers() {
        use crate::host::completion::seam;

        let _guard = seam::lock_retention_tests();
        let gen = GpuChaChaAwgn::new(42, 0, 256).expect("build generator");
        let stream = HipStream::new().expect("create stream");
        let mut scratch = gen.new_stream_scratch().expect("pinned staging");
        let allocations = [gen.d_out.allocation(), scratch.out.allocation()];
        let mut out = vec![0.0f32; 256];

        seam::fail_next_wait(seam::injected_failure());
        let first = gen.noise_samples_into_on_stream(0, &mut out, &stream, &mut scratch);
        assert_eq!(first, Err(seam::injected_failure()));
        let reuse = gen.noise_samples_into_on_stream(0, &mut out, &stream, &mut scratch);
        assert_eq!(reuse, Err(seam::injected_failure()));

        let fresh_stream = HipStream::new().unwrap();
        let other = GpuChaChaAwgn::new(42, 0, 1).unwrap();
        assert_eq!(
            other.noise_samples_into_on_stream(0, &mut out, &fresh_stream, &mut scratch),
            Err(seam::injected_failure())
        );

        let mut fresh = gen.new_stream_scratch().unwrap();
        assert_eq!(
            gen.noise_samples_into_on_stream(0, &mut out, &fresh_stream, &mut fresh),
            Err(seam::injected_failure())
        );
        assert_eq!(gen.raw_words(0, 1), Err(seam::injected_failure()));
        assert_eq!(
            gen.noise_samples(0, usize::MAX),
            Err(seam::injected_failure())
        );
        assert_eq!(
            gen.enqueue_noise_samples(0, 1, &fresh_stream),
            Err(seam::injected_failure())
        );
        drop((gen, scratch));
        seam::assert_operands_retained();
        for allocation in allocations.into_iter().flatten() {
            assert!(
                !seam::freed(allocation),
                "{allocation:?} must stay allocated"
            );
        }
    }

    #[cfg(feature = "hip")]
    #[test]
    fn queued_generator_survives_an_unrelated_dispatch_wait() {
        use crate::host::completion::seam;
        use crate::permanent::{dispatch_permanent_batch_instrumented, PermanentField};

        let _guard = seam::lock_retention_tests();
        for keep_generator in [false, true] {
            for fail in [false, true] {
                let stream = HipStream::new().unwrap();
                let mut generator = Some(GpuChaChaAwgn::new(42, stream.device_id(), 1).unwrap());
                let gen = generator.as_ref().unwrap();
                let operands = [
                    gen.d_key.allocation().unwrap(),
                    gen.d_out.allocation().unwrap(),
                ];
                seam::start_recording();
                for base in [0, 4] {
                    gen.enqueue_noise_samples(base, 1, &stream).unwrap();
                }
                assert_eq!(seam::wait_count(), 0);
                assert_eq!(seam::kernel_operands(), operands.repeat(2));
                if !keep_generator {
                    drop(generator.take());
                }
                for id in operands {
                    assert_eq!(seam::free_count(id), 0);
                }

                let dispatch =
                    dispatch_permanent_batch_instrumented(PermanentField::F3, &[1], 1, 1, &stream)
                        .unwrap();
                let dispatch_ids = seam::copy_endpoints();
                assert_eq!(dispatch_ids.len(), 4);
                let _idle = stream.is_idle().unwrap();
                if dispatch.is_complete().unwrap() {
                    dispatch.phase_timings().unwrap();
                }
                assert_eq!(seam::wait_count(), 0);
                if fail {
                    seam::fail_next_wait(seam::injected_failure());
                    assert_eq!(dispatch.finish(), Err(seam::injected_failure()));
                    if let Some(gen) = &generator {
                        let fresh = HipStream::new().unwrap();
                        assert_eq!(
                            gen.enqueue_noise_samples(0, 1, &fresh),
                            Err(seam::injected_failure())
                        );
                        assert_eq!(seam::wait_count(), 1);
                        assert_eq!(seam::kernel_operands().len(), 6);
                    }
                } else {
                    dispatch.finish().unwrap();
                }
                if keep_generator {
                    assert!(operands.iter().all(|&id| seam::free_count(id) == 0));
                }
                drop(generator);
                for id in operands.into_iter().chain(dispatch_ids) {
                    assert_eq!(
                        completion::ensure_unretained([Some(id)]),
                        if fail {
                            Err(seam::injected_failure())
                        } else {
                            Ok(())
                        }
                    );
                    assert_eq!(seam::free_count(id), usize::from(!fail));
                }
            }
        }
    }

    #[cfg(feature = "hip")]
    #[test]
    fn empty_enqueue_leaves_generator_reusable_after_wait_failure() {
        use crate::host::completion::seam;
        let _guard = seam::lock_retention_tests();
        let stream = HipStream::new().unwrap();
        let gen = GpuChaChaAwgn::new(42, stream.device_id(), 1).unwrap();
        gen.enqueue_noise_samples(0, 0, &stream).unwrap();
        assert!(seam::kernel_operands().is_empty());
        assert_eq!(seam::wait_count(), 0);
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(stream.synchronize(), Err(seam::injected_failure()));
        let fresh = HipStream::new().unwrap();
        gen.enqueue_noise_samples(0, 1, &fresh).unwrap();
        fresh.synchronize().unwrap();
    }

    #[cfg(feature = "hip")]
    #[test]
    fn stream_teardown_settles_queued_generator() {
        use crate::host::completion::seam;
        let _guard = seam::lock_retention_tests();
        for fail in [true, false] {
            let stream = HipStream::new().unwrap();
            let gen = GpuChaChaAwgn::new(42, stream.device_id(), 1).unwrap();
            seam::start_recording();
            gen.enqueue_noise_samples(0, 1, &stream).unwrap();
            drop(gen);
            if fail {
                seam::fail_next_wait(seam::injected_failure());
            }
            drop(stream);
            assert_eq!(seam::wait_count(), 1);
            for id in seam::kernel_operands() {
                assert_eq!(
                    completion::ensure_unretained([Some(id)]),
                    if fail {
                        Err(seam::injected_failure())
                    } else {
                        Ok(())
                    }
                );
                assert_eq!(seam::free_count(id), usize::from(!fail));
            }
        }
    }

    #[test]
    fn test_key_derivation_matches_rand_chacha_seed_from_u64() {
        for seed in [0u64, 1, 123, 0xDEAD_BEEF_CAFE_F00D, u64::MAX] {
            let key_bytes: Vec<u8> = chacha20_key_from_seed(seed)
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            let mut from_key = ChaCha20Rng::from_seed(key_bytes.try_into().unwrap());
            let mut from_seed = ChaCha20Rng::seed_from_u64(seed);
            for i in 0..64 {
                assert_eq!(
                    from_key.next_u32(),
                    from_seed.next_u32(),
                    "seed {seed} word {i}"
                );
            }
        }
    }
}
