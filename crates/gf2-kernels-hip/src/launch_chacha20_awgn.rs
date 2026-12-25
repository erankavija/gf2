//! Safe host wrappers for the device ChaCha20 + Box-Muller AWGN kernel
//! (`hip/chacha20_awgn.hip`). [`GpuChaChaAwgn::noise_samples`] runs on the
//! default stream with synchronous transfers.
//! [`GpuChaChaAwgn::noise_samples_into_on_stream`] orders the launch and the
//! read-back on a caller-owned [`HipStream`], staging the read-back through
//! pinned memory because a synchronous `hipMemcpy` executes on the NULL stream
//! and serializes against every other blocking stream on the device.
//! `test_noise_on_stream_matches_default_stream` checks that both paths return
//! bit-identical samples.

use crate::host::completion::{self, StreamCompletion};
use crate::host::{DeviceBuffer, DeviceId, HipStream, PinnedHostBuffer};
use crate::{check_hip, check_kernel_sizes, ffi, HipError};

/// Pinned host staging for [`GpuChaChaAwgn::noise_samples_into_on_stream`],
/// sized for one generator's `capacity` and `Send`-only: one per worker thread.
///
/// A call whose stream wait fails keeps the staging allocated for the life of
/// the process; every later call with this scratch returns that failure.
pub struct AwgnStreamScratch {
    out: PinnedHostBuffer<u32>,
    capacity: usize,
}

impl std::fmt::Debug for AwgnStreamScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwgnStreamScratch")
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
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
    device_id: DeviceId,
    capacity: usize,
}

impl std::fmt::Debug for GpuChaChaAwgn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuChaChaAwgn")
            .field("capacity", &self.capacity)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl GpuChaChaAwgn {
    /// Builds a generator for the 32-byte ChaCha20 key `key`, with a zero nonce,
    /// on `device_id`. The output buffer has `capacity` 4-byte lanes: the
    /// maximum words or samples per call.
    ///
    /// # Errors
    ///
    /// Returns [`HipError`] if device allocation or the key upload fails (an
    /// OOM is [`HipError::OutOfMemory`]).
    ///
    /// # Panics
    ///
    /// Panics if `capacity` exceeds `i32::MAX`.
    ///
    /// # Complexity
    ///
    /// O(`capacity`) device memory.
    pub fn new(key: [u8; 32], device_id: DeviceId, capacity: usize) -> Result<Self, HipError> {
        check_kernel_sizes(&[capacity]);
        let key: [u32; 8] = std::array::from_fn(|i| {
            u32::from_le_bytes(std::array::from_fn(|byte| key[4 * i + byte]))
        });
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
    pub fn device_id(&self) -> DeviceId {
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
    /// compares the words with a host `ChaCha20Rng::from_seed(key)`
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
            // and writes exactly `n_words` words; the FFI returns the launch's error.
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
        self.d_out.copy_to_host(&mut out)?;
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
        let mut lanes = vec![0u32; out.len()];
        self.d_out.copy_to_host(&mut lanes)?;
        lanes_to_f32(&lanes, out);
        Ok(())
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
        lanes_to_f32(scratch.out.as_slice(), out);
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

/// Fills `out` from the leading device lanes, which hold `f32` bit patterns.
fn lanes_to_f32(lanes: &[u32], out: &mut [f32]) {
    for (dst, &bits) in out.iter_mut().zip(lanes) {
        *dst = f32::from_bits(bits);
    }
}

// `GpuChaChaAwgn` is `Send` by auto-derive; this assertion keeps it so.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<GpuChaChaAwgn>();
};

#[cfg(all(test, feature = "hip"))]
mod tests {
    use super::*;

    #[test]
    fn default_words_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_chacha20_words", 2, 0, || {
            let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1)?;
            gen.raw_words(0, 1)
        });
    }

    #[test]
    fn default_noise_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_chacha20_awgn", 2, 0, || {
            let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1)?;
            gen.noise_samples(0, 1)
        });
    }

    #[test]
    fn default_noise_into_waits_on_every_exit() {
        crate::host::completion::seam::check_device_launch("launch_chacha20_awgn", 2, 0, || {
            let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1)?;
            gen.noise_samples_into(0, &mut [0.0])
        });
    }

    #[test]
    fn test_raw_words_match_the_host_generator_of_the_key() {
        use rand::{RngCore as _, SeedableRng as _};

        let key = std::array::from_fn(|i| i as u8);
        let gen = GpuChaChaAwgn::new(key, DeviceId::default(), 65).expect("build generator");
        let mut host = rand_chacha::ChaCha20Rng::from_seed(key);
        for base in [0, 16, 1 << 20, (1 << 64) - (1 << 20)] {
            host.set_word_pos(base);
            let expected: Vec<u32> = (0..65).map(|_| host.next_u32()).collect();
            assert_eq!(gen.raw_words(base, 65).unwrap(), expected, "at {base}");
        }
    }

    #[test]
    #[should_panic(expected = "base_word_pos exceeds u64")]
    fn test_position_beyond_u64_panics() {
        let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1).expect("build generator");
        let _ = gen.raw_words(1 << 64, 1);
    }

    #[test]
    fn test_noise_on_stream_matches_default_stream() {
        let capacity = 256usize;
        let gen =
            GpuChaChaAwgn::new([42; 32], DeviceId::default(), capacity).expect("build generator");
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

    #[test]
    fn noise_buffers_complete_on_blocking_and_non_blocking_streams() {
        use crate::host::completion::seam;

        const SAMPLES: usize = 64;
        let blocking = HipStream::new().unwrap();
        let device = blocking.device_id();
        let non_blocking = HipStream::new_non_blocking().unwrap();
        let blocking_gen = GpuChaChaAwgn::new([42; 32], device, SAMPLES).unwrap();
        let non_blocking_gen = GpuChaChaAwgn::new([43; 32], device, SAMPLES).unwrap();
        let cases = [
            (&blocking, blocking_gen, [42; 32], 16),
            (&non_blocking, non_blocking_gen, [43; 32], 32),
        ];
        let expected = cases.each_ref().map(|(_, _, key, base)| {
            GpuChaChaAwgn::new(*key, device, SAMPLES)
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

    #[test]
    fn test_noise_on_stream_returns_after_its_work_completes() {
        let gen =
            GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1 << 16).expect("build generator");
        let stream = HipStream::new().expect("create stream");
        let mut scratch = gen.new_stream_scratch().expect("pinned staging");
        let mut out = vec![0.0f32; 1 << 16];
        gen.noise_samples_into_on_stream(0, &mut out, &stream, &mut scratch)
            .expect("stream-ordered noise");
        crate::host::completion::seam::assert_waited_on(&stream);
    }

    #[test]
    fn noise_on_stream_unwind_after_copy_waits_before_free() {
        use crate::host::completion::seam;

        let stream = &HipStream::new().unwrap();
        let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1).unwrap();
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

    /// A failed wait replaces a recoverable enqueue error, not a fatal one.
    #[test]
    fn noise_on_stream_ranks_the_enqueue_and_wait_errors() {
        use crate::host::completion::seam;

        let _guard = seam::lock_retention_tests();
        let fatal = HipError::Hip {
            code: 98,
            context: "injected enqueue failure",
        };
        let recoverable = HipError::OutOfMemory {
            device_id: DeviceId::default(),
            bytes_requested: 1,
        };
        for (enqueue, reported) in [
            (fatal.clone(), fatal),
            (recoverable, seam::injected_failure()),
        ] {
            seam::start_recording();
            let stream = HipStream::new().unwrap();
            let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1).unwrap();
            let mut scratch = gen.new_stream_scratch().unwrap();
            seam::fail_after_copy(enqueue);
            seam::fail_next_wait(seam::injected_failure());
            for expected in [reported, seam::injected_failure()] {
                assert_eq!(
                    gen.noise_samples_into_on_stream(0, &mut [0.0], &stream, &mut scratch),
                    Err(expected)
                );
            }
            drop((gen, scratch));
            seam::assert_operands_retained();
        }
    }

    #[test]
    fn test_noise_on_stream_failed_wait_retains_buffers() {
        use crate::host::completion::seam;

        let _guard = seam::lock_retention_tests();
        let gen = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 256).expect("build generator");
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
        let other = GpuChaChaAwgn::new([42; 32], DeviceId::default(), 1).unwrap();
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

    #[test]
    fn queued_generator_survives_another_generators_wait() {
        use crate::host::completion::seam;

        let _guard = seam::lock_retention_tests();
        for keep_generator in [false, true] {
            for fail in [false, true] {
                let stream = HipStream::new().unwrap();
                let mut generator =
                    Some(GpuChaChaAwgn::new([42; 32], stream.device_id(), 1).unwrap());
                let gen = generator.as_ref().unwrap();
                let operands = [
                    gen.d_key.allocation().unwrap(),
                    gen.d_out.allocation().unwrap(),
                ];
                let other = GpuChaChaAwgn::new([43; 32], stream.device_id(), 1).unwrap();
                let mut scratch = other.new_stream_scratch().unwrap();
                let other_operands = [
                    other.d_key.allocation().unwrap(),
                    other.d_out.allocation().unwrap(),
                    scratch.out.allocation().unwrap(),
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

                stream.is_idle().unwrap();
                assert_eq!(seam::wait_count(), 0);
                let expected = if fail {
                    seam::fail_next_wait(seam::injected_failure());
                    Err(seam::injected_failure())
                } else {
                    Ok(())
                };
                assert_eq!(
                    other.noise_samples_into_on_stream(0, &mut [0.0], &stream, &mut scratch),
                    expected
                );
                assert_eq!(seam::wait_count(), 1);
                assert_eq!(seam::kernel_operands().len(), 6);
                if let (true, Some(gen)) = (fail, &generator) {
                    let fresh = HipStream::new().unwrap();
                    assert_eq!(gen.enqueue_noise_samples(0, 1, &fresh), expected);
                    assert_eq!(seam::wait_count(), 1);
                    assert_eq!(seam::kernel_operands().len(), 6);
                }
                if keep_generator {
                    assert!(operands.iter().all(|&id| seam::free_count(id) == 0));
                }
                drop((generator, other, scratch));
                for id in operands.into_iter().chain(other_operands) {
                    assert_eq!(completion::ensure_unretained([Some(id)]), expected);
                    assert_eq!(seam::free_count(id), usize::from(!fail));
                }
            }
        }
    }

    /// A failed wait of the caller retains the queued operands, and later calls
    /// report it without another wait.
    #[test]
    fn direct_wait_failure_retains_queued_operands() {
        use crate::host::completion::seam;
        let _guard = seam::lock_retention_tests();
        let stream = HipStream::new().unwrap();
        let gen = GpuChaChaAwgn::new([42; 32], stream.device_id(), 1).unwrap();
        gen.enqueue_noise_samples(0, 1, &stream).unwrap();
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(stream.synchronize(), Err(seam::injected_failure()));
        assert_eq!(stream.synchronize(), Err(seam::injected_failure()));
        assert_eq!(seam::wait_count(), 1);
        drop(gen);
        for id in seam::kernel_operands() {
            assert_eq!(
                completion::ensure_unretained([Some(id)]),
                Err(seam::injected_failure())
            );
            assert_eq!(seam::free_count(id), 0);
        }
    }

    #[test]
    fn empty_enqueue_leaves_generator_reusable_after_wait_failure() {
        use crate::host::completion::seam;
        let _guard = seam::lock_retention_tests();
        let stream = HipStream::new().unwrap();
        let gen = GpuChaChaAwgn::new([42; 32], stream.device_id(), 1).unwrap();
        gen.enqueue_noise_samples(0, 0, &stream).unwrap();
        assert!(seam::kernel_operands().is_empty());
        assert_eq!(seam::wait_count(), 0);
        seam::fail_next_wait(seam::injected_failure());
        assert_eq!(stream.synchronize(), Err(seam::injected_failure()));
        let fresh = HipStream::new().unwrap();
        gen.enqueue_noise_samples(0, 1, &fresh).unwrap();
        fresh.synchronize().unwrap();
    }

    #[test]
    fn stream_teardown_settles_queued_generator() {
        use crate::host::completion::seam;
        let _guard = seam::lock_retention_tests();
        for fail in [true, false] {
            let stream = HipStream::new().unwrap();
            let gen = GpuChaChaAwgn::new([42; 32], stream.device_id(), 1).unwrap();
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
}
