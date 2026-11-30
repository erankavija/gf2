//! Host-side HIP infrastructure: [`HipStream`] and [`HipStreamPool`]
//! ([`streams`]), [`HipEvent`] and [`HipEventSpan`] timing resources
//! ([`events`]), [`DeviceBuffer<T>`] and [`PinnedHostBuffer<T>`] ([`alloc`]),
//! and [`GfxTarget`] detection ([`arch`]).
//! Every `unsafe` FFI call sits behind a wrapper with a `// SAFETY:` comment;
//! the wrappers are safe except the asynchronous pinned copies, whose
//! `# Safety` sections state what the caller owes until the stream drains.
//! Explicit streams and per-device default-stream state own the allocations
//! their queued work can touch. A failed stream wait or device wait retains the
//! allocations pending in the corresponding state and prevents their reuse.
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
mod device;
pub(crate) use device::DefaultStream;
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
/// Returns [`crate::HipError::Hip`] if the current device query or device wait fails.
/// A failed wait retains all pending default-stream allocations on that device
/// for the life of the process. Later device waits and default-stream submissions
/// return the saved cause. A failure can retain work covered by an overlapping
/// successful wait. Explicit streams release their owners on their own waits.
pub fn synchronize_device() -> Result<(), crate::HipError> {
    device::synchronize_current()
}
