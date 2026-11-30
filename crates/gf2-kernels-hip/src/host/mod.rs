//! Host-side HIP infrastructure: [`HipStream`] and [`HipStreamPool`]
//! ([`streams`]), [`HipEvent`] and [`HipEventSpan`] timing resources
//! ([`events`]), [`DeviceBuffer<T>`] and [`PinnedHostBuffer<T>`] ([`alloc`]),
//! and [`GfxTarget`] detection ([`arch`]).
//! Every `unsafe` FFI call sits behind a wrapper with a `// SAFETY:` comment;
//! the wrappers are safe except the asynchronous pinned copies, whose
//! `# Safety` sections state what the caller owes until the stream drains.
//! The crate's safe stream paths discharge that obligation themselves: they
//! wait on the copy stream before returning reusable buffers to a caller.
//! An in-flight permanent dispatch owns the buffers until finish or drop. A
//! failed wait permanently retains its allocations and prevents their reuse.
//!
//! [`HipStream`]: streams::HipStream
//! [`HipStreamPool`]: streams::HipStreamPool
//! [`HipEvent`]: events::HipEvent
//! [`HipEventSpan`]: events::HipEventSpan
//! [`DeviceBuffer<T>`]: alloc::DeviceBuffer
//! [`PinnedHostBuffer<T>`]: alloc::PinnedHostBuffer
//! [`GfxTarget`]: arch::GfxTarget

pub mod alloc;
pub mod arch;
pub(crate) mod completion;
pub mod events;
pub mod streams;

pub use alloc::{device_mem_info, device_mem_info_for, DeviceBuffer, PinnedHostBuffer};
pub use arch::GfxTarget;
pub use events::{HipEvent, HipEventSpan};
pub use streams::{HipStream, HipStreamPool};

/// Waits for all work on the calling host thread's current HIP device.
///
/// # Errors
///
/// Returns [`crate::HipError::Hip`] if `hipDeviceSynchronize` fails.
pub fn synchronize_device() -> Result<(), crate::HipError> {
    // SAFETY: hipDeviceSynchronize takes no pointers or caller-owned state.
    crate::check_hip(
        unsafe { crate::ffi::hip_device_synchronize() },
        "hipDeviceSynchronize",
    )
}
