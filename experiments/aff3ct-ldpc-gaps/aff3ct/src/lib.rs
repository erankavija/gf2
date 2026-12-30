//! AFF3CT LDPC decoder handles and post-timing replay.

mod selection;

pub use selection::{candidates, inventory, Format, Kind, MinStar, Rule, Selection};

use aff3ct_ldpc_gaps::arm::Precision;
use serde::Serialize;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_float, c_int, c_uchar, c_void};
use std::path::Path;
use std::sync::Mutex;

extern "C" {
    fn a3_new(
        alist_path: *const c_char,
        k: c_int,
        n: c_int,
        n_ite: c_int,
        kind: *const c_char,
        implem: *const c_char,
        min: *const c_char,
        simd: *const c_char,
        bits: c_int,
        norm_factor: c_float,
        offset: c_float,
        enable_syndrome: c_int,
        quant_scale: c_float,
        quant_limit: c_float,
        counting: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut c_void;
    fn a3_lanes(bits: c_int) -> c_int;
    fn a3_clone(handle: *mut c_void) -> *mut c_void;
    fn a3_frames_per_wave(handle: *mut c_void) -> c_int;
    fn a3_name(handle: *mut c_void) -> *const c_char;
    fn a3_specialization(handle: *mut c_void) -> *const c_char;
    fn a3_decode(
        handle: *mut c_void,
        llrs: *const c_float,
        bits_out: *mut c_uchar,
        frames: c_int,
    ) -> c_int;
    fn a3_decode_counted(
        handle: *mut c_void,
        llrs: *const c_float,
        bits_out: *mut c_uchar,
        frames: c_int,
        iterations: *mut c_int,
    ) -> c_int;
    fn a3_free(handle: *mut c_void);
}

/// Serializes clones: AFF3CT documents no concurrent `clone()` of one module.
static CLONE: Mutex<()> = Mutex::new(());

/// The AFF3CT tree this harness links, as its build script read it.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct LinkedAff3ct {
    pub revision: &'static str,
    pub static_library_sha256: &'static str,
}

pub const LINKED_AFF3CT: LinkedAff3ct = LinkedAff3ct {
    revision: env!("LDPC_THROUGHPUT_AFF3CT_REVISION"),
    static_library_sha256: env!("LDPC_THROUGHPUT_AFF3CT_LIBRARY_SHA256"),
};

/// What a handle's name states about its decoder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ObservedDecoder {
    /// AFF3CT's module name.
    pub class: String,
    /// MIPP's instruction set of the translation unit.
    pub backend: String,
    /// Frames one native decode consumes.
    pub wave_frames: usize,
}

impl ObservedDecoder {
    /// Reads the `<class> backend=<backend> wave=<frames>` name the shim
    /// handle composes.
    fn parse(name: &str) -> Option<Self> {
        let (rest, wave) = name.rsplit_once(" wave=")?;
        let (class, backend) = rest.rsplit_once(" backend=")?;
        Some(Self {
            class: class.to_owned(),
            backend: backend.to_owned(),
            wave_frames: wave.parse().ok()?,
        })
    }
}

/// Frames one inter-frame SIMD wave holds in `precision` on this build.
#[must_use]
pub fn lanes(precision: Precision) -> usize {
    // SAFETY: the shim function takes and returns plain integers.
    let lanes = unsafe { a3_lanes(selection::bits(precision)) };
    usize::try_from(lanes).expect("a lane count")
}

/// An owned AFF3CT decoder handle.
pub struct Handle {
    /// Non-null, from `a3_new` or `a3_clone`, freed on drop.
    raw: *mut c_void,
    /// LLRs the shim reads per frame.
    n: usize,
    /// Decision bytes the shim writes per frame.
    k: usize,
}

// SAFETY: a handle owns its decoder and buffers exclusively; the harness moves
// each handle to one worker thread.
unsafe impl Send for Handle {}
// SAFETY: the shared-reference methods only read the decoder (`wave`, `name`)
// or clone it under the `CLONE` lock; decoding needs `&mut self`.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `raw` came from a shim constructor or `a3_clone` and is
        // freed once.
        unsafe { a3_free(self.raw) };
    }
}

/// `k`, `n` and the iteration cap as the shim's integers.
fn shim_dimensions(
    k: usize,
    n: usize,
    iteration_cap: u32,
) -> Result<(c_int, c_int, c_int), String> {
    if k == 0 || k > n {
        return Err(format!("no ({n}, {k}) code has an information window"));
    }
    let shim_int = |value: usize, what: &str| {
        c_int::try_from(value).map_err(|_| format!("{what} {value} exceeds the shim's integer"))
    };
    Ok((
        shim_int(k, "k")?,
        shim_int(n, "n")?,
        shim_int(iteration_cap as usize, "the iteration cap")?,
    ))
}

/// Size of the buffer a shim constructor writes its refusal into.
const ERROR_BYTES: usize = 512;

impl Handle {
    /// Builds the selected decoder over the recorded AList with the factory of
    /// the linked archive.
    ///
    /// # Errors
    ///
    /// Before any AFF3CT call, returns the reason of [`Selection::validate`],
    /// an error when `0 < k <= n` fails or a dimension or the cap exceeds the
    /// shim's integer, and an error when a layered schedule is asked to run
    /// past a passing syndrome. Afterwards, returns AFF3CT's message when it
    /// rejects the configuration, and an error when the archive built another
    /// specialization than the selected one.
    pub fn build(
        alist: &Path,
        k: usize,
        n: usize,
        syndrome_stopping: bool,
        selection: &Selection,
    ) -> Result<Self, String> {
        selection.validate()?;
        if !syndrome_stopping && selection.kind != Kind::Flooding {
            return Err("AFF3CT's layered schedules stop on a passing syndrome".to_owned());
        }
        let handle = Self::create(alist, k, n, syndrome_stopping, selection, false)?;
        handle.check_specialization(selection)?;
        Ok(handle)
    }

    /// AFF3CT's factory substitutes the legacy decoder for the inter-frame
    /// horizontal-layered ones in an archive built without aligned `new`.
    fn check_specialization(&self, selection: &Selection) -> Result<(), String> {
        let built = self.specialization();
        let matches = selection
            .specialization()
            .iter()
            .all(|fragment| built.contains(fragment.as_str()));
        matches
            .then_some(())
            .ok_or_else(|| format!("the archive built {built} for {selection:?}"))
    }

    /// Builds the replay prototype of the matched comparator, which counts
    /// iterations and whose clones are AFF3CT's plain decoder.
    ///
    /// # Errors
    ///
    /// As [`Self::build`], and for a selection other than scalar flooding f32
    /// NMS.
    pub fn counting(
        alist: &Path,
        k: usize,
        n: usize,
        syndrome_stopping: bool,
        selection: &Selection,
    ) -> Result<Self, String> {
        selection.validate()?;
        if !matches!(
            selection,
            Selection {
                kind: Kind::Flooding,
                inter: false,
                format: Format::F32,
                rule: Rule::Normalized(_),
                ..
            }
        ) {
            return Err("only scalar flooding f32 NMS counts iterations".to_owned());
        }
        Self::create(alist, k, n, syndrome_stopping, selection, true)
    }

    /// Calls the shim constructor on an already validated selection.
    fn create(
        alist: &Path,
        k: usize,
        n: usize,
        syndrome_stopping: bool,
        selection: &Selection,
        counting: bool,
    ) -> Result<Self, String> {
        let (shim_k, shim_n, shim_cap) = shim_dimensions(k, n, selection.iteration_cap)?;
        let text = |value: &str| CString::new(value).map_err(|e| e.to_string());
        let alist = text(&alist.to_string_lossy())?;
        let names = selection.factory_names();
        let (kind, implem) = (text(names.kind)?, text(names.implem)?);
        let (min, simd) = (text(names.min)?, text(names.simd)?);
        let (quant_scale, quant_limit) = selection.format.quantizer().unwrap_or((1.0, 0.0));
        let mut error = [0 as c_char; ERROR_BYTES];
        // SAFETY: every pointer is a live NUL-terminated buffer for the call,
        // `error` is a live buffer of the length passed, and the shim reports
        // failure by returning null.
        let raw = unsafe {
            a3_new(
                alist.as_ptr(),
                shim_k,
                shim_n,
                shim_cap,
                kind.as_ptr(),
                implem.as_ptr(),
                min.as_ptr(),
                simd.as_ptr(),
                selection::bits(selection.format.precision()),
                selection.factor(),
                selection.offset(),
                c_int::from(syndrome_stopping),
                quant_scale,
                quant_limit,
                c_int::from(counting),
                error.as_mut_ptr(),
                ERROR_BYTES as c_int,
            )
        };
        Self::owned(raw, &error, &format!("{selection:?}"), n, k)
    }

    /// The handle a shim constructor returned, or its refusal of `what` from
    /// `error`.
    fn owned(
        raw: *mut c_void,
        error: &[c_char; ERROR_BYTES],
        what: &str,
        n: usize,
        k: usize,
    ) -> Result<Self, String> {
        if raw.is_null() {
            // SAFETY: `error` starts zeroed and the shim terminates what it
            // writes inside the buffer, so a NUL lies within it.
            let message = unsafe { CStr::from_ptr(error.as_ptr()) };
            // The lines after the first are a stack trace.
            let message = message.to_string_lossy();
            let reason = message.lines().next().unwrap_or_default();
            return Err(format!("aff3ct rejected {what}: {reason}"));
        }
        Ok(Self { raw, n, k })
    }

    /// An independent handle from AFF3CT's `clone()` of this decoder; it
    /// counts no iterations.
    ///
    /// # Errors
    ///
    /// Returns an error when the clone fails.
    pub fn replicate(&self) -> Result<Self, String> {
        let _serialized = CLONE.lock().map_err(|e| e.to_string())?;
        // SAFETY: `raw` is a live shim handle; the clone reads it only, and
        // the lock excludes a concurrent clone.
        let raw = unsafe { a3_clone(self.raw) };
        if raw.is_null() {
            return Err("aff3ct could not clone the decoder".to_owned());
        }
        // The shim's clone copies the source's K and N.
        Ok(Self {
            raw,
            n: self.n,
            k: self.k,
        })
    }

    /// Frames one native decode consumes.
    #[must_use]
    pub fn wave(&self) -> usize {
        // SAFETY: `raw` is a live shim handle.
        let wave = unsafe { a3_frames_per_wave(self.raw) };
        usize::try_from(wave).unwrap_or(0)
    }

    /// AFF3CT's decoder name with the observed SIMD backend and wave size.
    #[must_use]
    pub fn name(&self) -> String {
        // SAFETY: `raw` is live and owns the returned NUL-terminated string,
        // which is copied before the borrow of `self` ends.
        unsafe { CStr::from_ptr(a3_name(self.raw)) }
            .to_string_lossy()
            .into_owned()
    }

    /// The C++ type of the decoder, which names its schedule, rule and LLR
    /// type.
    #[must_use]
    pub fn specialization(&self) -> String {
        // SAFETY: as in `name`.
        unsafe { CStr::from_ptr(a3_specialization(self.raw)) }
            .to_string_lossy()
            .into_owned()
    }

    /// The decoder class, backend and wave size the handle reports.
    ///
    /// # Errors
    ///
    /// Returns an error when the name and the wave entry disagree.
    pub fn observed(&self) -> Result<ObservedDecoder, String> {
        let name = self.name();
        ObservedDecoder::parse(&name)
            .filter(|observed| observed.wave_frames > 0 && observed.wave_frames == self.wave())
            .ok_or_else(|| format!("the handle name {name:?} states no decoder of its wave"))
    }

    /// Decodes `frames` frames of `n` f32 LLRs into `k` decision bytes each.
    ///
    /// # Panics
    ///
    /// Panics when `frames` is not a positive number of whole waves, when
    /// `llrs` does not hold exactly `frames * n` LLRs or `decisions` exactly
    /// `frames * k` bytes, or when AFF3CT fails.
    pub fn decode(&mut self, llrs: &[f32], decisions: &mut [u8], frames: usize) {
        let frames = self.checked_frames(llrs, decisions, frames);
        // SAFETY: `raw` is live; the shim reads `frames * n` LLRs and writes
        // `frames * k` bytes, the lengths `checked_frames` established.
        let status = unsafe { a3_decode(self.raw, llrs.as_ptr(), decisions.as_mut_ptr(), frames) };
        assert_eq!(status, 0, "AFF3CT decode failed");
    }

    /// Decodes as [`Self::decode`] and returns the iterations of each wave.
    ///
    /// # Panics
    ///
    /// As [`Self::decode`], and when the handle counts no iterations, as a
    /// clone does.
    pub fn decode_counted(
        &mut self,
        llrs: &[f32],
        decisions: &mut [u8],
        frames: usize,
    ) -> Vec<u32> {
        let shim_frames = self.checked_frames(llrs, decisions, frames);
        let mut iterations = vec![0 as c_int; frames / self.wave()];
        // SAFETY: as in `decode`, and the shim writes one entry of
        // `iterations` per wave, `frames / wave` of them.
        let status = unsafe {
            a3_decode_counted(
                self.raw,
                llrs.as_ptr(),
                decisions.as_mut_ptr(),
                shim_frames,
                iterations.as_mut_ptr(),
            )
        };
        assert_eq!(status, 0, "AFF3CT decode failed");
        iterations
            .into_iter()
            .map(|count| u32::try_from(count).expect("a counting handle"))
            .collect()
    }

    /// The frame count as the shim takes it, once the buffers hold exactly
    /// what the shim reads and writes for it (`@/inv/caller-trusted-fast-paths`).
    fn checked_frames(&self, llrs: &[f32], decisions: &[u8], frames: usize) -> c_int {
        let wave = self.wave();
        assert!(
            wave > 0 && frames > 0 && frames.is_multiple_of(wave),
            "whole native waves"
        );
        assert_eq!(
            Some(llrs.len()),
            frames.checked_mul(self.n),
            "{frames} frames of {} LLRs",
            self.n
        );
        assert_eq!(
            Some(decisions.len()),
            frames.checked_mul(self.k),
            "{frames} frames of {} decision bytes",
            self.k
        );
        c_int::try_from(frames).expect("a frame count within the shim's integer")
    }
}

/// One worker's AFF3CT clone and decision buffer.
pub struct Aff3ctWorker {
    pub handle: Handle,
    pub decisions: Vec<u8>,
    frames: usize,
}

impl Aff3ctWorker {
    /// Clones `prototype` for a worker decoding `frames` frames per call.
    ///
    /// # Errors
    ///
    /// Returns an error when the clone fails or `frames` is not a whole
    /// number of native waves.
    pub fn new(prototype: &Handle, frames: usize, k: usize) -> Result<Self, String> {
        let handle = prototype.replicate()?;
        let wave = handle.wave();
        if wave == 0 || !frames.is_multiple_of(wave) {
            return Err(format!(
                "a {frames}-frame batch is not whole {wave}-frame waves"
            ));
        }
        Ok(Self {
            handle,
            decisions: vec![0; frames * k],
            frames,
        })
    }

    /// Replays the repeated prefix on its counting prototype after timing.
    ///
    /// The matched comparator has one frame per native wave.
    ///
    /// # Errors
    ///
    /// Returns an error when replay decisions differ from this worker's final
    /// decisions. `prototype` must have the same settings as the timed clone.
    ///
    /// # Panics
    ///
    /// As [`Handle::decode_counted`].
    pub fn replay_iterations(
        &self,
        prototype: &mut Handle,
        llrs: &[f32],
    ) -> Result<Vec<u32>, String> {
        let mut decisions = vec![0; self.decisions.len()];
        let iterations = prototype.decode_counted(llrs, &mut decisions, self.frames);
        if decisions != self.decisions {
            return Err("AFF3CT replay decisions differ from timed-worker decisions".to_owned());
        }
        Ok(iterations
            .into_iter()
            .flat_map(|count| std::iter::repeat_n(count, prototype.wave()))
            .collect())
    }

    /// Decodes the prefix, including input copying and decision extraction.
    pub fn decode_batch(&mut self, llrs: &[f32]) {
        self.handle.decode(llrs, &mut self.decisions, self.frames);
        std::hint::black_box(&self.decisions);
    }
}

impl aff3ct_ldpc_gaps::error_count::Decoder for Aff3ctWorker {
    fn decode(&mut self, llrs: &[f32]) -> std::io::Result<(&[u8], Vec<String>)> {
        self.decode_batch(llrs);
        Ok((&self.decisions, Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        candidates, inventory, lanes, Aff3ctWorker, Format, Handle, Kind, MinStar, ObservedDecoder,
        Precision, Rule, Selection,
    };
    use aff3ct_ldpc_gaps::bundle::write_alist;
    use aff3ct_ldpc_gaps::frames::chunk_frames;
    use gf2_coding::ldpc::{nr_5g::NrBaseGraph, LdpcCode, LdpcEncoder};
    use std::os::raw::c_int;
    use std::path::Path;

    const N: usize = 7;
    const K: usize = 4;
    const CAP: u32 = 20;

    fn alist() -> (gf2_core::test_scratch::Scratch, std::path::PathBuf) {
        let directory = gf2_core::test_scratch::scratch("aff3ct-ldpc-gaps");
        let path = directory.join("h.alist");
        let text = "7 3\n3 4\n1 1 2 1 2 2 3\n4 4 4\n\
                    1 0 0\n2 0 0\n1 2 0\n3 0 0\n1 3 0\n2 3 0\n1 2 3\n\
                    1 3 5 7\n2 3 6 7\n4 5 6 7\n";
        std::fs::write(&path, text).expect("alist");
        (directory, path)
    }

    fn matched(iteration_cap: u32) -> Selection {
        Selection {
            kind: Kind::Flooding,
            inter: false,
            format: Format::F32,
            rule: Rule::Normalized(0.75),
            iteration_cap,
        }
    }

    /// The counting prototype of the matched comparator.
    fn selected() -> Handle {
        let (_directory, path) = alist();
        Handle::counting(&path, K, N, true, &matched(CAP)).expect("decoder")
    }

    /// The all-zero codeword with one unreliable wrong position per frame.
    fn llrs(frames: usize) -> Vec<f32> {
        let mut llrs = vec![4.0f32; frames * N];
        for frame in 0..frames {
            llrs[frame * N + frame % N] = -0.5;
        }
        llrs
    }

    #[test]
    fn a_clone_decodes_as_the_counting_prototype() {
        {
            let mut prototype = selected();
            let wave = prototype.wave();
            let frames = 3 * wave;
            let llrs = llrs(frames);
            let mut counted = vec![1u8; frames * K];
            let iterations = prototype.decode_counted(&llrs, &mut counted, frames);
            assert_eq!(counted, vec![0u8; frames * K]);
            assert_eq!(iterations.len(), frames / wave);
            assert!(iterations.iter().all(|count| (1..CAP).contains(count)));

            let mut worker = Aff3ctWorker::new(&prototype, frames, K).expect("clone");
            worker.decode_batch(&llrs);
            assert_eq!(worker.decisions, counted);
        }
    }

    #[test]
    fn post_timing_replay_matches_each_reused_workers_prefix_decisions() {
        let mut prototype = selected();
        let frames = 8;
        let mut llrs = llrs(frames);
        for (frame, values) in llrs.as_chunks_mut::<N>().0.iter_mut().enumerate() {
            if frame % 2 == 1 {
                for value in values {
                    *value = -*value;
                }
            }
        }
        for _ in 0..2 {
            let mut worker = Aff3ctWorker::new(&prototype, frames, K).expect("clone");
            for _ in 0..3 {
                worker.decode_batch(&llrs);
            }
            let timed = worker.decisions.clone();
            let iterations = worker
                .replay_iterations(&mut prototype, &llrs)
                .expect("replay");
            assert_eq!(worker.decisions, timed);
            assert_eq!(iterations.len(), frames);
            assert!(iterations.iter().all(|count| (1..=CAP).contains(count)));
            worker.decisions[0] ^= 1;
            assert!(worker.replay_iterations(&mut prototype, &llrs).is_err());
        }
    }

    /// Decodes one wave with buffers `llr_delta` and `decision_delta`
    /// elements off the decoder's dimensions.
    fn decode_off_by(
        mut prototype: Handle,
        llr_delta: isize,
        decision_delta: isize,
        counted: bool,
    ) {
        let wave = prototype.wave();
        let llrs = vec![4.0f32; (wave * N).saturating_add_signed(llr_delta)];
        let mut decisions = vec![0u8; (wave * K).saturating_add_signed(decision_delta)];
        if counted {
            prototype.decode_counted(&llrs, &mut decisions, wave);
        } else {
            prototype.decode(&llrs, &mut decisions, wave);
        }
    }

    #[test]
    #[should_panic(expected = "LLRs")]
    fn a_decode_refuses_undersized_llrs() {
        decode_off_by(selected(), -1, 0, false);
    }

    #[test]
    #[should_panic(expected = "LLRs")]
    fn a_decode_refuses_oversized_llrs() {
        decode_off_by(selected(), 1, 0, false);
    }

    #[test]
    #[should_panic(expected = "decision bytes")]
    fn a_decode_refuses_undersized_decisions() {
        decode_off_by(selected(), 0, -1, false);
    }

    #[test]
    #[should_panic(expected = "decision bytes")]
    fn a_decode_refuses_oversized_decisions() {
        decode_off_by(selected(), 0, 1, false);
    }

    #[test]
    #[should_panic(expected = "LLRs")]
    fn a_counted_decode_refuses_undersized_llrs() {
        decode_off_by(selected(), -1, 0, true);
    }

    #[test]
    #[should_panic(expected = "decision bytes")]
    fn a_counted_decode_refuses_undersized_decisions() {
        decode_off_by(selected(), 0, -1, true);
    }

    #[test]
    #[should_panic(expected = "LLRs")]
    fn a_selected_decoder_refuses_undersized_llrs() {
        decode_off_by(selected(), -1, 0, false);
    }

    #[test]
    #[should_panic(expected = "decision bytes")]
    fn a_selected_decoder_refuses_undersized_decisions() {
        decode_off_by(selected(), 0, -1, false);
    }

    /// One LLR and one decision byte per frame divide by the frame count.
    #[test]
    #[should_panic(expected = "LLRs")]
    fn a_decode_refuses_one_element_per_frame() {
        let mut prototype = selected();
        let wave = prototype.wave();
        prototype.decode(&vec![4.0f32; wave], &mut vec![0u8; wave], wave);
    }

    #[test]
    fn dimensions_outside_the_shim_integer_are_refused() {
        let wide = c_int::MAX as usize + 1;
        let build = |k, n| {
            let (_directory, path) = alist();
            Handle::build(&path, k, n, true, &matched(CAP))
        };
        assert!(build(K, wide).is_err());
        assert!(build(wide, N).is_err());
        assert!(build(0, N).is_err());
    }

    #[test]
    fn a_handle_reports_the_decoder_of_its_wave() {
        let prototype = selected();
        let observed = prototype.observed().expect("observed");
        assert_eq!(observed.wave_frames, prototype.wave());
        assert!(prototype.name().starts_with(&observed.class));
        assert!(!observed.backend.is_empty());
        assert_eq!(
            prototype.replicate().expect("clone").observed(),
            prototype.observed()
        );
    }

    #[test]
    fn a_handle_name_parses_from_its_last_fields() {
        assert_eq!(
            ObservedDecoder::parse("Class backend=A B wave=8"),
            Some(ObservedDecoder {
                class: "Class".to_owned(),
                backend: "A B".to_owned(),
                wave_frames: 8,
            })
        );
        assert_eq!(ObservedDecoder::parse("Class backend=A wave=x"), None);
        assert_eq!(ObservedDecoder::parse("Class wave=8"), None);
    }

    #[test]
    fn an_unreadable_alist_is_refused_with_its_path() {
        let refused = Handle::build(
            std::path::Path::new("absent.alist"),
            K,
            N,
            true,
            &matched(CAP),
        );
        assert!(refused.err().expect("refused").contains("absent.alist"));
    }

    /// Two tree positions with their parity, and a cycle of three checks: H
    /// rows `{0, 1, 5}`, `{2, 3, 6}`, `{3, 4, 7}` and `{4, 2, 8}`. Positions
    /// `0..5` carry information.
    struct Fixture {
        _directory: gf2_core::test_scratch::Scratch,
        path: std::path::PathBuf,
    }

    impl Fixture {
        const N: usize = 9;
        const K: usize = 5;
        /// Magnitude of a reliable LLR.
        const STRONG: f32 = 4.0;

        fn new() -> Self {
            let directory = gf2_core::test_scratch::scratch("aff3ct-ldpc-gaps");
            let path = directory.join("h.alist");
            let text = "9 4\n2 3\n1 1 2 2 2 1 1 1 1\n3 3 3 3\n\
                        1 0\n1 0\n2 4\n2 3\n3 4\n1 0\n2 0\n3 0\n4 0\n\
                        1 2 6\n3 4 7\n4 5 8\n3 5 9\n";
            std::fs::write(&path, text).expect("alist");
            Self {
                _directory: directory,
                path,
            }
        }

        fn build(&self, selection: &Selection) -> Handle {
            Handle::build(&self.path, Self::K, Self::N, true, selection)
                .unwrap_or_else(|error| panic!("{selection:?}: {error}"))
        }

        /// A nonzero codeword, one of 31 by frame index.
        fn codeword(frame: usize) -> [u8; Self::N] {
            let message = 1 + frame % 31;
            let bit = |i: usize| (message >> i & 1) as u8;
            let [a, b, c, d, e] = [0, 1, 2, 3, 4].map(bit);
            [a, b, c, d, e, a ^ b, c ^ d, d ^ e, e ^ c]
        }

        /// Codeword LLRs of `magnitude` with one weak wrong sign per frame.
        fn weak_reversals(frames: usize, magnitude: f32) -> Vec<f32> {
            (0..frames)
                .flat_map(|frame| {
                    let word = Self::codeword(frame);
                    (0..Self::N).map(move |i| {
                        let sign = if word[i] == 1 { -1.0 } else { 1.0 };
                        sign * if i == frame % Self::N {
                            -0.5
                        } else {
                            magnitude
                        }
                    })
                })
                .collect()
        }

        fn information(frames: usize) -> Vec<u8> {
            (0..frames)
                .flat_map(|frame| Self::codeword(frame)[..Self::K].to_vec())
                .collect()
        }

        /// Replaces the tree component of `frame` by LLRs whose check no rule
        /// ever satisfies: the information bits stay zero and the stronger
        /// parity bit stays one.
        fn stall(llrs: &mut [f32], decisions: &mut [u8], frame: usize) {
            let llrs = &mut llrs[frame * Self::N..][..Self::N];
            (llrs[0], llrs[1], llrs[5]) = (0.5, 0.5, -1.0);
            decisions[frame * Self::K..][..2].fill(0);
        }
    }

    /// The runnable part of the inventories of both comparison codes.
    fn runnable() -> Vec<Selection> {
        let mut selections: Vec<Selection> = Vec::new();
        for corpus in ["dvb-t2-r12", "nr-bg1-r12"] {
            for selection in inventory(corpus).expect("inventory") {
                if selection.validate().is_ok() && !selections.contains(&selection) {
                    selections.push(selection);
                }
            }
        }
        assert!(!selections.is_empty());
        selections
    }

    fn decode(handle: &mut Handle, llrs: &[f32]) -> Vec<u8> {
        let frames = llrs.len() / Fixture::N;
        let mut decisions = vec![2; frames * Fixture::K];
        handle.decode(llrs, &mut decisions, frames);
        decisions
    }

    #[test]
    fn every_runnable_candidate_projects_the_corrected_information_bits() {
        let fixture = Fixture::new();
        for selection in runnable() {
            let prototype = fixture.build(&selection);
            let lanes = if selection.inter {
                lanes(selection.format.precision())
            } else {
                1
            };
            assert_eq!(prototype.wave(), lanes, "{selection:?}");
            let mut worker = Aff3ctWorker::new(&prototype, lanes, Fixture::K).expect("clone");
            let input = Fixture::weak_reversals(2 * lanes, Fixture::STRONG);
            let want = Fixture::information(2 * lanes);
            for (llrs, expected) in input
                .chunks_exact(lanes * Fixture::N)
                .zip(want.chunks_exact(lanes * Fixture::K))
            {
                let (decisions, _) =
                    aff3ct_ldpc_gaps::error_count::Decoder::decode(&mut worker, llrs).unwrap();
                assert_eq!(decisions, expected, "{selection:?}");
            }
        }
    }

    /// The grid's largest batch, which whole INTER i8 waves fill.
    #[test]
    fn every_candidate_of_a_batch_32_cell_decodes_the_whole_batch() {
        const BATCH: usize = 32;
        let fixture = Fixture::new();
        let mut inter_i8 = Vec::new();
        let cells = ["nr-bg1-r12", "dvb-t2-r12"]
            .map(|corpus| candidates(corpus, BATCH, lanes).expect("candidates"));
        for candidate in cells.into_iter().flatten() {
            if candidate.excluded.is_some() {
                continue;
            }
            let [kind, simd, precision] = &candidate.words;
            let selection = Selection::parse(kind, simd, precision).expect("words");
            let prototype = fixture.build(&selection);
            let mut worker = Aff3ctWorker::new(&prototype, BATCH, Fixture::K).expect("clone");
            worker.decode_batch(&Fixture::weak_reversals(BATCH, Fixture::STRONG));
            assert_eq!(
                worker.decisions,
                Fixture::information(BATCH),
                "{selection:?}"
            );
            let whole_wave = simd == "INTER" && precision.starts_with("i8");
            if whole_wave && !inter_i8.contains(kind) {
                inter_i8.push(kind.clone());
            }
        }
        let mut expected = Vec::new();
        if BATCH.is_multiple_of(lanes(Precision::I8)) {
            for schedule in ["flooding", "horizontal-layered", "vertical-layered"] {
                for rule in ["ms", "oms-0.5", "ams-min"] {
                    expected.extend([25, 50].map(|cap| format!("{schedule}:{rule}:{cap}")));
                }
            }
        }
        assert_eq!(inter_i8, expected);
    }

    #[test]
    fn every_runnable_candidate_saturates_large_llrs() {
        let fixture = Fixture::new();
        for selection in runnable() {
            let mut handle = fixture.build(&selection);
            let frames = handle.wave();
            assert_eq!(
                decode(&mut handle, &Fixture::weak_reversals(frames, 1e6)),
                Fixture::information(frames),
                "{selection:?}"
            );
        }
    }

    /// A stalled lane keeps its wave iterating to the cap. Its companions, the
    /// next wave and every clone decode as if it were absent.
    #[test]
    fn a_stalled_lane_leaves_companions_later_waves_and_clones_unchanged() {
        let fixture = Fixture::new();
        for selection in runnable() {
            let mut handle = fixture.build(&selection);
            let frames = handle.wave();
            let easy = Fixture::weak_reversals(frames, Fixture::STRONG);
            let corrected = Fixture::information(frames);
            let (mut mixed, mut expected) = (easy.clone(), corrected.clone());
            Fixture::stall(&mut mixed, &mut expected, frames - 1);

            assert_eq!(decode(&mut handle, &mixed), expected, "{selection:?}");
            let mut used = handle.replicate().expect("clone");
            for decoder in [&mut handle, &mut used] {
                assert_eq!(decode(decoder, &easy), corrected, "{selection:?}");
                assert_eq!(decode(decoder, &mixed), expected, "{selection:?}");
            }
        }
    }

    #[test]
    fn the_archive_check_tells_every_specialization_apart() {
        let fixture = Fixture::new();
        let mut selections = runnable();
        selections.sort_by_key(Selection::specialization);
        selections.dedup_by_key(|selection| selection.specialization());
        for (i, built) in selections.iter().enumerate() {
            let handle = fixture.build(built);
            for (j, wanted) in selections.iter().enumerate() {
                assert_eq!(
                    handle.check_specialization(wanted).is_ok(),
                    i == j,
                    "{built:?} for {wanted:?}"
                );
            }
        }
    }

    /// AMS with the plain minimum decodes as MS: on noisy frames, some
    /// converging and some not, every hard decision after every iteration is
    /// equal. A wave stops after the first iteration whose decisions satisfy
    /// all checks in all its lanes, so equal decisions at each cap also mean
    /// equal iteration counts and equal wave stopping.
    fn plain_minimum_ams_iterates_and_stops_as_min_sum(kind: Kind) {
        const CAPS: u32 = 50;
        let code = LdpcCode::nr_5g(NrBaseGraph::Bg1, 4);
        let n = code.n();
        let directory = gf2_core::test_scratch::scratch("aff3ct-ldpc-gaps");
        let path = directory.join("h.alist");
        write_alist(code.tanner_matrix(), &path).expect("alist");
        let encoder = LdpcEncoder::new(code.clone()).expect("encoder");
        let noisy = |variance, scale: f32| -> Vec<Vec<f32>> {
            chunk_frames(&encoder, variance, 1, 0)
                .take(32)
                .map(|(_, llrs)| llrs.iter().map(|llr| llr.value() * scale).collect())
                .collect()
        };
        // Min-sum is invariant to the LLR scale. The small one keeps the i8
        // decoders in range at the code's high variable degrees; at full scale
        // they saturate or wrap.
        const IN_RANGE: f32 = 1.0 / 16.0;
        let (mild, severe) = (noisy(0.4, IN_RANGE), noisy(4.0, IN_RANGE));
        let mut mixed = mild.clone();
        for (frame, severe) in mixed.iter_mut().zip(severe).step_by(2) {
            *frame = severe;
        }
        let llrs = [mild, mixed, noisy(0.4, 1.0)].concat().concat();
        let frames = llrs.len() / n;
        let satisfied = |word: &[u8]| {
            (0..code.m()).all(|row| {
                let ones = code.tanner_matrix().row_iter(row).filter(|&v| word[v] == 1);
                ones.count() % 2 == 0
            })
        };

        let mut compared = 0;
        // The scale of the quantizer changes the input alone, so the scales
        // that every code's inventory holds stand for the others.
        for min_sum in inventory("nr-bg1-r12").expect("inventory") {
            if min_sum.validate().is_err() {
                continue;
            }
            // The inventory's caps are 25 and 50; take each configuration once.
            if (min_sum.kind, min_sum.rule, min_sum.iteration_cap) != (kind, Rule::MinSum, CAPS) {
                continue;
            }
            // With every position in the information window, the decisions are
            // the whole hard-decided word.
            let decisions = |rule, iteration_cap| {
                let selection = Selection {
                    rule,
                    iteration_cap,
                    ..min_sum
                };
                let mut handle = Handle::build(&path, n, n, true, &selection)
                    .unwrap_or_else(|error| panic!("{selection:?}: {error}"));
                let mut words = vec![2; frames * n];
                handle.decode(&llrs, &mut words, frames);
                (handle.wave(), words)
            };
            let mut stops: Vec<Option<u32>> = Vec::new();
            let mut mixed_wave = false;
            for cap in 1..=CAPS {
                let (wave, words) = decisions(Rule::MinSum, cap);
                let ams = decisions(Rule::MinStar(MinStar::Min), cap);
                assert!(ams == (wave, words.clone()), "{min_sum:?} at cap {cap}");
                stops.resize(frames / wave, None);
                for (stop, words) in stops.iter_mut().zip(words.chunks(wave * n)) {
                    let valid = words.chunks(n).filter(|word| satisfied(word)).count();
                    if valid == wave {
                        stop.get_or_insert(cap);
                    }
                    mixed_wave |= valid > 0 && valid < wave;
                }
            }
            // The frames exercise early stops, failures at the cap and, with
            // several lanes, converged companions of a failing one.
            assert!(stops.iter().flatten().any(|&stop| stop > 1), "{min_sum:?}");
            assert!(stops.contains(&None), "{min_sum:?}");
            assert_eq!(mixed_wave, min_sum.inter, "{min_sum:?}");
            compared += 1;
        }
        // Scalar in four precisions and INTER in three.
        assert_eq!(compared, 7);
    }

    #[test]
    fn plain_minimum_ams_is_min_sum_under_flooding() {
        plain_minimum_ams_iterates_and_stops_as_min_sum(Kind::Flooding);
    }

    #[test]
    fn plain_minimum_ams_is_min_sum_under_horizontal_layers() {
        plain_minimum_ams_iterates_and_stops_as_min_sum(Kind::HorizontalLayered);
    }

    #[test]
    fn plain_minimum_ams_is_min_sum_under_vertical_layers() {
        plain_minimum_ams_iterates_and_stops_as_min_sum(Kind::VerticalLayered);
    }

    #[test]
    fn a_refused_candidate_reaches_no_constructor() {
        let absent = Path::new("absent.alist");
        let mut refused = 0;
        for selection in inventory("dvb-t2-r12").expect("inventory") {
            let error = Handle::build(absent, K, N, true, &selection)
                .err()
                .expect("an absent AList builds nothing");
            match selection.validate() {
                Ok(()) => assert!(error.contains("absent.alist"), "{selection:?}: {error}"),
                Err(reason) => {
                    assert_eq!(error, reason, "{selection:?}");
                    refused += 1;
                }
            }
        }
        assert!(refused > 0);
        for (kind, format, rule) in [
            (Kind::Flooding, Format::F64, Rule::MinSum),
            (Kind::HorizontalLayered, Format::F64, Rule::SumProduct),
            (Kind::VerticalLayered, Format::F64, Rule::Offset(0.5)),
            (Kind::LegacyLayered, Format::F64, Rule::MinSum),
            (Kind::Flooding, Format::I8(4.0), Rule::Normalized(0.75)),
            (Kind::LegacyLayered, Format::I8(4.0), Rule::MinSum),
        ] {
            let selection = Selection {
                kind,
                inter: true,
                format,
                rule,
                iteration_cap: CAP,
            };
            assert!(selection.validate().is_err(), "{selection:?}");
        }
    }

    /// The exclusions are AFF3CT's own refusals, apart from the undefined
    /// constructors, which run nowhere, and the degenerate min-star rules.
    /// Each AFF3CT exception resolves a stack trace, so one rule stands for
    /// each schedule, precision and reason.
    #[test]
    fn the_library_refuses_what_the_inventory_excludes_as_unimplemented() {
        let fixture = Fixture::new();
        let mut seen = Vec::new();
        for selection in inventory("dvb-t2-r12").expect("inventory") {
            let degenerate = selection.kind != Kind::LegacyLayered
                && matches!(
                    selection.rule,
                    Rule::MinStar(MinStar::Linear | MinStar::Exact)
                );
            let undefined = selection.inter && selection.format.precision() == Precision::F64;
            let Err(reason) = selection.validate() else {
                continue;
            };
            let case = (selection.kind, selection.format.precision(), reason);
            if degenerate || undefined || seen.contains(&case) {
                continue;
            }
            seen.push(case);
            assert!(
                Handle::create(
                    &fixture.path,
                    Fixture::K,
                    Fixture::N,
                    true,
                    &selection,
                    false
                )
                .is_err(),
                "{selection:?}"
            );
        }
    }

    #[test]
    fn a_parameter_the_decoder_cannot_represent_is_refused() {
        let with = |format, rule| Selection {
            format,
            rule,
            ..matched(CAP)
        };
        for (format, rule, accepted) in [
            (Format::I8(4.0), Rule::Normalized(0.875), true),
            (Format::I8(4.0), Rule::Normalized(0.8), false),
            (Format::F32, Rule::Normalized(0.8), true),
            (Format::F32, Rule::Normalized(0.0), false),
            (Format::F32, Rule::Normalized(1.5), false),
            (Format::F32, Rule::Normalized(f32::NAN), false),
            (Format::I8(4.0), Rule::Offset(0.25), true),
            (Format::I8(4.0), Rule::Offset(0.3), false),
            (Format::I8(2.0), Rule::Offset(0.5), true),
            (Format::I8(1.0), Rule::Offset(0.5), false),
            (Format::I8(0.5), Rule::MinSum, true),
            (Format::I8(0.0), Rule::MinSum, false),
            (Format::I16(f32::INFINITY), Rule::MinSum, false),
            (Format::F64, Rule::Offset(0.3), true),
            (Format::F64, Rule::Offset(-0.5), false),
        ] {
            let selection = with(format, rule);
            assert_eq!(selection.validate().is_ok(), accepted, "{selection:?}");
        }
        // The largest offset each message type holds, one quantum more, a
        // product past f32 and one that vanishes.
        for (scale, format, largest) in [
            (4.0, Format::I8 as fn(f32) -> Format, 127.0),
            (64.0, Format::I16, 32767.0),
        ] {
            for (scale, offset, reason) in [
                (scale, largest / scale, None),
                (scale, (largest + 1.0) / scale, Some("exceeds")),
                (1e30, 1e30, Some("exceeds")),
                (1e-30, 1e-30, Some("vanishes")),
            ] {
                let selection = with(format(scale), Rule::Offset(offset));
                match (selection.validate(), reason) {
                    (Ok(()), None) => assert_eq!(selection.offset(), largest),
                    (Err(error), Some(word)) => assert!(error.contains(word), "{error}"),
                    (result, _) => panic!("{selection:?}: {result:?}"),
                }
            }
        }
        let parsed = Selection::parse("flooding:oms-64:50", "none", "i8q4").expect("words");
        assert!(parsed.validate().is_err());
        assert!(matched(0).validate().is_err());
        assert_eq!(with(Format::I8(4.0), Rule::Offset(0.5)).offset(), 2.0);
        assert_eq!(with(Format::I16(64.0), Rule::Offset(0.5)).offset(), 32.0);
        assert_eq!(with(Format::F32, Rule::Offset(0.5)).offset(), 0.5);
    }

    /// The scale reaches the decoder: codeword LLRs below half a quantum at the
    /// coarse scale round to zero.
    #[test]
    fn the_quantizer_scale_decides_which_llrs_survive() {
        let fixture = Fixture::new();
        for (scale, survives) in [(4.0, true), (0.25, false)] {
            let selection = Selection {
                format: Format::I8(scale),
                rule: Rule::MinSum,
                ..matched(CAP)
            };
            let llrs = Fixture::weak_reversals(1, 1.0);
            let decided = decode(&mut fixture.build(&selection), &llrs);
            assert_eq!(
                decided == Fixture::information(1),
                survives,
                "{selection:?}"
            );
        }
    }

    #[test]
    fn a_layered_schedule_refuses_to_ignore_the_syndrome() {
        let fixture = Fixture::new();
        for (kind, accepted) in [(Kind::Flooding, true), (Kind::HorizontalLayered, false)] {
            let selection = Selection {
                kind,
                ..matched(CAP)
            };
            let built = Handle::build(&fixture.path, Fixture::K, Fixture::N, false, &selection);
            assert_eq!(built.is_ok(), accepted, "{selection:?}");
        }
    }

    #[test]
    fn only_the_matched_comparator_counts_iterations() {
        let (_directory, path) = alist();
        let layered = Selection {
            kind: Kind::HorizontalLayered,
            ..matched(CAP)
        };
        assert!(Handle::counting(&path, K, N, true, &layered).is_err());
        let plain = Handle::build(&path, K, N, true, &matched(CAP)).expect("decoder");
        let clone = selected().replicate().expect("clone");
        assert_eq!(clone.specialization(), plain.specialization());
    }

    #[test]
    fn a_cell_lists_every_candidate_once_and_gives_each_exclusion_a_reason() {
        let lanes = |precision| match precision {
            Precision::I8 => 32,
            Precision::I16 => 16,
            Precision::F32 | Precision::F64 => 8,
        };
        for corpus in ["dvb-t2-r12", "nr-bg1-r12"] {
            let selections = inventory(corpus).expect("inventory");
            for batch in [1, 8, 16, 32] {
                let cell = candidates(corpus, batch, lanes).expect("candidates");
                assert_eq!(cell.len(), selections.len());
                for (candidate, selection) in cell.iter().zip(&selections) {
                    let [kind, simd, precision] = &candidate.words;
                    assert_eq!(
                        Selection::parse(kind, simd, precision).as_ref(),
                        Ok(selection)
                    );
                    let fits = !selection.inter
                        || batch.is_multiple_of(lanes(selection.format.precision()));
                    assert_eq!(
                        candidate.excluded.is_none(),
                        selection.validate().is_ok() && fits,
                        "{candidate:?} batch {batch}"
                    );
                }
                let mut words: Vec<_> = cell.iter().map(|candidate| &candidate.words).collect();
                words.sort();
                words.dedup();
                assert_eq!(words.len(), cell.len());
            }
        }
        assert!(inventory("other").is_err());
    }

    /// A selected scale adds one candidate beside the common one and leaves
    /// every other setting alone. Plain-minimum AMS takes the scales of MS.
    #[test]
    fn a_selected_scale_adds_one_runnable_candidate_beside_the_common_scale() {
        let common = [Format::I8(4.0), Format::I16(64.0), Format::F32, Format::F64];
        for (corpus, added) in [("dvb-t2-r12", true), ("nr-bg1-r12", false)] {
            let selections = inventory(corpus).expect("inventory");
            let selected: Vec<_> = selections
                .iter()
                .filter(|selection| !common.contains(&selection.format))
                .collect();
            assert_eq!(!selected.is_empty(), added, "{corpus}");
            for selection in selected {
                assert_eq!(selection.validate(), Ok(()), "{selection:?}");
                let beside = |rule| {
                    selections
                        .iter()
                        .filter(|other| {
                            let same = Selection {
                                format: other.format,
                                rule,
                                ..*selection
                            };
                            **other == same && other.format.precision() == Precision::I8
                        })
                        .map(|other| other.format)
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    beside(selection.rule),
                    [Format::I8(4.0), selection.format],
                    "{selection:?}"
                );
                if selection.rule == Rule::MinSum {
                    assert_eq!(beside(Rule::MinStar(MinStar::Min)), beside(Rule::MinSum));
                }
            }
        }
    }

    #[test]
    fn words_outside_the_inventory_are_refused() {
        for (kind, simd, precision) in [
            ("flooding", "none", "f32"),
            ("sideways:ms:50", "none", "f32"),
            ("flooding:nms:50", "none", "f32"),
            ("flooding:nms-x:50", "none", "f32"),
            ("flooding:gala:50", "none", "f32"),
            ("flooding:ms:many", "none", "f32"),
            ("flooding:ms:50", "INTRA", "f32"),
            ("flooding:ms:50", "none", "f16"),
            ("flooding:ms:50", "none", "i8"),
            ("flooding:ms:50", "none", "f32q4"),
            ("flooding:ms:50", "none", "i8qx"),
        ] {
            assert!(
                Selection::parse(kind, simd, precision).is_err(),
                "{kind} {simd} {precision}"
            );
        }
    }
}
