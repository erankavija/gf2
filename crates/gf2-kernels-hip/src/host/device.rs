//! Completion of default-stream launches on the calling thread's device.

use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use super::alloc::{current_device, restore_device, Owner};
use super::completion::{CompletionTarget, StreamState};
use crate::{check_hip, ffi, HipError};

#[derive(Default)]
pub(super) struct DeviceStates(Mutex<BTreeMap<i32, Arc<StreamState>>>);

impl DeviceStates {
    fn get(&self, device_id: i32) -> Arc<StreamState> {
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

fn state(device_id: i32) -> Arc<StreamState> {
    #[cfg(all(test, feature = "hip"))]
    if let Some(state) = TEST_DEVICES.with_borrow(|map| map.as_ref().map(|map| map.get(device_id)))
    {
        return state;
    }
    static DEVICES: DeviceStates = DeviceStates(Mutex::new(BTreeMap::new()));
    DEVICES.get(device_id)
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
    previous: Option<i32>,
    // HIP device selection belongs to this host thread.
    _thread: PhantomData<Rc<()>>,
}

impl DefaultStream {
    pub(crate) fn select(device_id: i32) -> Result<Self, HipError> {
        let current = current_device()?;
        let state = state(device_id);
        let previous = (current != device_id).then_some(current);
        if previous.is_some() {
            // SAFETY: HIP validates the device index.
            check_hip(unsafe { ffi::hip_set_device(device_id) }, "hipSetDevice")?;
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
            if let Err(cause) = check_hip(restore_device(previous), "hipSetDevice(restore)") {
                use std::io::Write;
                let _ = writeln!(std::io::stderr().lock(), "HIP device restore: {cause}");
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
                drop(explicit.submit([b.owner()]).unwrap());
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
    #[ignore = "external: requires two HIP devices"]
    fn cleanup_uses_the_launch_device_and_restores_the_callers_device() {
        let mut device_count = 0;
        // SAFETY: `device_count` is a valid writable out-pointer.
        crate::check_hip(
            unsafe { crate::ffi::hip_device_get_count(&mut device_count) },
            "hipGetDeviceCount",
        )
        .expect("query HIP device count");
        if device_count < 2 {
            eprintln!("skipped: {device_count} HIP device(s), this test needs two");
            return;
        }
        let _guard = seam::lock_retention_tests();
        with_test_devices(Default::default(), || {
            let _ambient = DefaultStream::select(1).unwrap();
            let buffer = DeviceBuffer::<u32>::new(1, 0).unwrap();
            let id = buffer.allocation().unwrap();
            {
                let launch_device = DefaultStream::select(0).unwrap();
                seam::fail_next_wait(seam::injected_failure());
                let launch = launch_device.run([buffer.owner()], || {
                    assert_eq!(current_device(), Ok(0));
                    Err(HipError::OutOfMemory {
                        device_id: 0,
                        bytes_requested: 4,
                    })
                });
                assert_eq!(launch, Err(seam::injected_failure()));
            }
            assert_eq!(current_device(), Ok(1));
            synchronize_device().unwrap();
            let _launch_device = DefaultStream::select(0).unwrap();
            assert_eq!(synchronize_device(), Err(seam::injected_failure()));
            drop(buffer);
            assert_eq!(seam::free_count(id), 0);
        });
    }
}
