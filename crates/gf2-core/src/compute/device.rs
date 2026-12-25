//! Identity of an accelerator device.

/// Index of a device among those the accelerator runtime makes visible.
///
/// The default is device 0. The runtime checks an index when a call selects
/// the device, so a value may name a device the host lacks.
///
/// `Debug` prints the bare index, as `Display` does: diagnostic dumps and logs
/// embed the `Debug` text of errors that name a device.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(i32);

impl DeviceId {
    /// The device with runtime index `index`.
    #[inline]
    #[must_use]
    pub const fn new(index: i32) -> Self {
        Self(index)
    }

    /// The runtime index, for a runtime call or a serialized record.
    #[inline]
    #[must_use]
    pub const fn index(self) -> i32 {
        self.0
    }
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::DeviceId;

    #[test]
    fn the_default_is_device_zero_and_both_formats_print_the_index() {
        assert_eq!(DeviceId::default(), DeviceId::new(0));
        assert_eq!(format!("{0} {0:?} {0:#?}", DeviceId::new(3)), "3 3 3");
    }
}
