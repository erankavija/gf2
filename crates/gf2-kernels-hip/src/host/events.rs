//! HIP timing events and stream-local event spans: [`HipEvent`] owns one
//! timing-enabled `hipEvent_t`, and [`HipEventSpan`] owns a start/stop pair and
//! reports a device-clock [`std::time::Duration`] only after its stop event is
//! complete. This module deliberately does not call `hipDeviceSynchronize`:
//! callers choose when to synchronize their own [`HipStream`] or poll the stop
//! event.

use std::ffi::c_void;
use std::ptr;
use std::time::Duration;

#[cfg(feature = "hip")]
use crate::host::on_device;
use crate::host::streams::HipStream;
use crate::{check_hip, ffi, HipError, HIP_ERROR_NOT_READY};

/// An RAII wrapper over a timing-enabled `hipEvent_t`.
pub struct HipEvent {
    raw: *mut c_void,
}

impl HipEvent {
    /// Creates a timing-enabled HIP event on the current HIP device.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if `hipEventCreate` fails.
    pub fn new() -> Result<Self, HipError> {
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a valid writable out-pointer. HIP writes a live
        // event handle on success; this wrapper takes sole ownership and its
        // Drop implementation destroys that handle exactly once.
        check_hip(unsafe { ffi::hip_event_create(&mut raw) }, "hipEventCreate")?;
        debug_assert!(
            !raw.is_null(),
            "hipEventCreate succeeded without returning an event handle"
        );
        Ok(Self { raw })
    }

    /// Creates a timing event in `device_id`'s HIP context, selecting the
    /// device for the call and then restoring the device that was current.
    #[cfg(feature = "hip")]
    pub(crate) fn new_on_device(device_id: i32) -> Result<Self, HipError> {
        on_device(device_id, Self::new)
    }

    /// Records this event on `stream` after all preceding stream work.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if the HIP runtime rejects the record call.
    pub fn record(&self, stream: &HipStream) -> Result<(), HipError> {
        // SAFETY: `self.raw` is a live event owned by this value and
        // `stream.as_raw()` is a live stream handle for the borrow's lifetime.
        // Both are passed unchanged to HIP and belong to the caller's context.
        check_hip(
            unsafe { ffi::hip_event_record(self.raw, stream.as_raw()) },
            "hipEventRecord",
        )
    }

    /// Returns whether this event has completed without blocking the host.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] for a HIP query error other than
    /// `hipErrorNotReady`.
    pub fn is_complete(&self) -> Result<bool, HipError> {
        // SAFETY: `self.raw` is a live event owned by this value and cannot be
        // destroyed concurrently because this method only borrows `self`.
        match unsafe { ffi::hip_event_query(self.raw) } {
            HIP_ERROR_NOT_READY => Ok(false),
            code => check_hip(code, "hipEventQuery").map(|()| true),
        }
    }

    /// Returns elapsed device time from `start` to this event, which the
    /// caller has observed complete.
    fn elapsed_since(&self, start: &Self) -> Result<Duration, HipError> {
        let mut milliseconds = 0.0_f32;
        // SAFETY: `milliseconds` is a writable f32 out-pointer. Both event
        // handles are live and timing-enabled. The caller has already queried
        // this stop event successfully, satisfying HIP's completion precondition.
        check_hip(
            unsafe { ffi::hip_event_elapsed_time(&mut milliseconds, start.raw, self.raw) },
            "hipEventElapsedTime",
        )?;
        Ok(Duration::from_secs_f64(f64::from(milliseconds) / 1_000.0))
    }
}

impl Drop for HipEvent {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` came from `hipEventCreate` in `new`, remains
            // solely owned by this value, and Drop runs exactly once. HIP owns
            // any pending device work; the returned teardown error cannot be
            // recovered during Rust destruction.
            unsafe {
                let _ = ffi::hip_event_destroy(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

/// A stream-local start/stop pair measured on HIP's device clock.
///
/// [`elapsed`](Self::elapsed) returns `hipErrorNotReady` until the stop event
/// has completed; it never returns a partial duration.
pub struct HipEventSpan {
    start: HipEvent,
    stop: HipEvent,
}

impl HipEventSpan {
    /// Creates an unrecorded start/stop event pair.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if either event cannot be created.
    pub fn new() -> Result<Self, HipError> {
        let start = HipEvent::new()?;
        let stop = HipEvent::new()?;
        Ok(Self { start, stop })
    }

    /// Creates an unrecorded event pair in `device_id`'s HIP context.
    #[cfg(feature = "hip")]
    pub(crate) fn new_on_device(device_id: i32) -> Result<Self, HipError> {
        let start = HipEvent::new_on_device(device_id)?;
        let stop = HipEvent::new_on_device(device_id)?;
        Ok(Self { start, stop })
    }

    /// Records the start marker on the caller-supplied stream.
    pub fn record_start(&self, stream: &HipStream) -> Result<(), HipError> {
        self.start.record(stream)
    }

    /// Records the stop marker on the caller-supplied stream.
    pub fn record_stop(&self, stream: &HipStream) -> Result<(), HipError> {
        self.stop.record(stream)
    }

    /// Raw handle of the start event, valid while the span is alive.
    #[cfg(feature = "hip")]
    pub(crate) fn start_raw(&self) -> *mut c_void {
        self.start.raw
    }

    /// Returns whether the span's stop marker has completed.
    pub fn is_complete(&self) -> Result<bool, HipError> {
        self.stop.is_complete()
    }

    /// Returns elapsed device time between the recorded markers.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] with code `hipErrorNotReady` if the stop event
    /// is incomplete.
    pub fn elapsed(&self) -> Result<Duration, HipError> {
        if !self.stop.is_complete()? {
            return Err(HipError::Hip {
                code: HIP_ERROR_NOT_READY,
                context: "hipEventQuery(stop): elapsed time requested before completion",
            });
        }
        self.stop.elapsed_since(&self.start)
    }

    /// Returns elapsed device time from `marker` to this span's start marker.
    #[cfg(feature = "hip")]
    pub(crate) fn elapsed_before_start(&self, marker: &HipEvent) -> Result<Duration, HipError> {
        if !self.start.is_complete()? {
            return Err(HipError::Hip {
                code: HIP_ERROR_NOT_READY,
                context: "hipEventQuery(start): device marker requested before completion",
            });
        }
        self.start.elapsed_since(marker)
    }
}

#[cfg(all(test, feature = "hip"))]
mod tests {
    use super::*;
    use crate::host::{current_device, DefaultStream};

    /// A stream can outlive the current-device selection that created it. Event
    /// creation must therefore explicitly target the stream's device before
    /// recording the event on that stream.
    #[test]
    fn scoped_events_record_on_stream_after_restoring_another_device() {
        let device_count = crate::host::test_device_count();
        if device_count < 2 {
            eprintln!("skipped: {device_count} HIP device(s), this test needs two");
            return;
        }

        let _ambient = DefaultStream::select(0).expect("select ambient device 0");
        let stream = on_device(1, HipStream::new).expect("create a stream on device 1");
        let marker = HipEvent::new_on_device(stream.device_id()).unwrap();
        let span = HipEventSpan::new_on_device(stream.device_id()).unwrap();
        assert_eq!(
            current_device(),
            Ok(0),
            "scoped event creation must restore the ambient current device"
        );

        marker.record(&stream).unwrap();
        span.record_start(&stream).unwrap();
        span.record_stop(&stream).unwrap();
        stream.synchronize().unwrap();
        span.elapsed().unwrap();
    }
}
