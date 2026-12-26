//! Device selection of the calling host thread, and completion of
//! default-stream launches. Every scoped selection restores the device that was
//! current: [`on_device`] around a runtime call, [`DefaultStream`] around a launch.

use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use super::alloc::Owner;
use super::completion::{CompletionTarget, StreamState};
use super::DeviceId;
use crate::{check_hip, ffi, HipError};

#[derive(Default)]
pub(super) struct DeviceStates(Mutex<BTreeMap<DeviceId, Arc<StreamState>>>);

impl DeviceStates {
    fn get(&self, device_id: DeviceId) -> Arc<StreamState> {
        let mut devices = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        devices.entry(device_id).or_default().clone()
    }
}

#[cfg(all(test, feature = "hip"))]
thread_local! {
    static TEST_DEVICES: std::cell::RefCell<Option<Arc<DeviceStates>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, feature = "hip"))]
pub(super) fn with_test_devices<T>(map: Arc<DeviceStates>, test: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<DeviceStates>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_DEVICES.set(self.0.take());
        }
    }
    let _restore = Restore(TEST_DEVICES.replace(Some(map)));
    test()
}

fn state(device_id: DeviceId) -> Arc<StreamState> {
    #[cfg(all(test, feature = "hip"))]
    if let Some(state) = TEST_DEVICES.with_borrow(|map| map.as_ref().map(|map| map.get(device_id)))
    {
        return state;
    }
    static DEVICES: DeviceStates = DeviceStates(Mutex::new(BTreeMap::new()));
    DEVICES.get(device_id)
}

/// Returns the calling host thread's current HIP device.
pub(crate) fn current_device() -> Result<DeviceId, HipError> {
    let mut current = 0;
    // SAFETY: HIP writes the current device index to a valid out-pointer.
    check_hip(unsafe { ffi::hip_get_device(&mut current) }, "hipGetDevice")?;
    Ok(DeviceId::new(current))
}

fn set_device(device_id: DeviceId, context: &'static str) -> Result<(), HipError> {
    // SAFETY: the call takes a device index, which HIP validates.
    check_hip(unsafe { ffi::hip_set_device(device_id.index()) }, context)
}

/// Runs `call` with `device_id` current and restores the device that was
/// current, also when `call` fails. An error of `call` precedes a restore
/// error, which drops the value of `call`.
pub(crate) fn on_device<T>(
    device_id: DeviceId,
    call: impl FnOnce() -> Result<T, HipError>,
) -> Result<T, HipError> {
    let previous = current_device()?;
    set_device(device_id, "hipSetDevice")?;
    let outcome = call();
    let restored = set_device(previous, "hipSetDevice(restore)");
    outcome.and_then(|value| restored.map(|()| value))
}

pub(super) fn synchronize_current() -> Result<(), HipError> {
    CompletionTarget::Device(&state(current_device()?)).wait(|_| {})
}

pub(super) fn raw_wait() -> Result<(), HipError> {
    #[cfg(all(test, feature = "hip"))]
    if let Some(result) = super::completion::seam::on_device_wait() {
        return result;
    }
    // SAFETY: hipDeviceSynchronize has no pointer arguments.
    check_hip(
        unsafe { ffi::hip_device_synchronize() },
        "hipDeviceSynchronize",
    )
}

pub(crate) struct DefaultStream {
    state: Arc<StreamState>,
    previous: Option<DeviceId>,
    // HIP device selection belongs to this host thread.
    _thread: PhantomData<Rc<()>>,
}

impl DefaultStream {
    pub(crate) fn select(device_id: DeviceId) -> Result<Self, HipError> {
        let current = current_device()?;
        let state = state(device_id);
        let previous = (current != device_id).then_some(current);
        if previous.is_some() {
            set_device(device_id, "hipSetDevice")?;
        }
        Ok(Self {
            state,
            previous,
            _thread: PhantomData,
        })
    }

    pub(crate) fn target(&self) -> CompletionTarget<'_> {
        CompletionTarget::Device(&self.state)
    }

    pub(crate) fn run<'a>(
        &self,
        operands: impl IntoIterator<Item = Option<&'a Owner>, IntoIter: Clone>,
        launch: impl FnOnce() -> Result<(), HipError>,
    ) -> Result<(), HipError> {
        let completion;
        let submission = self.state.submit(operands)?;
        completion = self.target().completion();
        let outcome = launch();
        drop(submission);
        completion.finish(outcome)
    }
}

impl Drop for DefaultStream {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            if let Err(cause) = set_device(previous, "hipSetDevice(restore)") {
                tracing::error!(%cause, "HIP device restore failed");
            }
        }
    }
}

#[cfg(all(test, feature = "hip"))]
mod tests {
    use super::*;
    use crate::host::completion::seam;
    use crate::host::{synchronize_device, DeviceBuffer, HipStream};

    #[test]
    fn public_wait_on_another_thread_releases_only_default_stream_owners() {
        let _guard = seam::lock_retention_tests();
        for fail in [false, true] {
            seam::start_recording();
            let map = Arc::new(DeviceStates::default());
            with_test_devices(map.clone(), || {
                let id = current_device().unwrap();
                let device = DefaultStream::select(id).unwrap();
                let explicit = HipStream::new().unwrap();
                let a = DeviceBuffer::<u32>::new(1, id).unwrap();
                let b = DeviceBuffer::<u32>::new(1, id).unwrap();
                let ids = [a.allocation().unwrap(), b.allocation().unwrap()];
                drop(device.state.submit([a.owner(), b.owner()]).unwrap());
                drop(explicit.pending.submit([b.owner()]).unwrap());
                drop((a, b));
                assert_eq!(ids.map(seam::free_count), [0, 0]);

                std::thread::spawn(move || {
                    with_test_devices(map, || {
                        let _selected = DefaultStream::select(id).unwrap();
                        if fail {
                            seam::fail_next_wait(seam::injected_failure());
                        }
                        let expected = if fail {
                            Err(seam::injected_failure())
                        } else {
                            Ok(())
                        };
                        assert_eq!(synchronize_device(), expected);
                        for id in ids {
                            assert_eq!(
                                crate::host::completion::ensure_unretained([Some(id)]),
                                expected
                            );
                        }
                        assert_eq!(ids.map(seam::free_count), [usize::from(!fail), 0]);
                    })
                })
                .join()
                .unwrap();
                explicit.synchronize().unwrap();
                assert_eq!(ids.map(seam::free_count), [0, usize::from(!fail)]);
            });
        }
    }

    #[test]
    fn cleanup_uses_the_launch_device_and_restores_the_callers_device() {
        let device_count = crate::host::test_device_count();
        if device_count < 2 {
            eprintln!("skipped: {device_count} HIP device(s), this test needs two");
            return;
        }
        let _guard = seam::lock_retention_tests();
        with_test_devices(Default::default(), || {
            let _ambient = DefaultStream::select(DeviceId::new(1)).unwrap();
            let buffer = DeviceBuffer::<u32>::new(1, DeviceId::default()).unwrap();
            let id = buffer.allocation().unwrap();
            {
                let launch_device = DefaultStream::select(DeviceId::default()).unwrap();
                seam::fail_next_wait(seam::injected_failure());
                let launch = launch_device.run([buffer.owner()], || {
                    assert_eq!(current_device(), Ok(DeviceId::default()));
                    Err(HipError::OutOfMemory {
                        device_id: DeviceId::default(),
                        bytes_requested: 4,
                    })
                });
                assert_eq!(launch, Err(seam::injected_failure()));
            }
            assert_eq!(current_device(), Ok(DeviceId::new(1)));
            synchronize_device().unwrap();
            let _launch_device = DefaultStream::select(DeviceId::default()).unwrap();
            assert_eq!(synchronize_device(), Err(seam::injected_failure()));
            drop(buffer);
            assert_eq!(seam::free_count(id), 0);
        });
    }
}
