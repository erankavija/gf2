//! HIP device architecture detection uses `gcnArchName` because architectures
//! such as gfx940 and gfx942 share a compute capability.

use super::DeviceId;
use crate::{check_hip, ffi, HipError};

/// Capacity of the arch-name buffer handed to `hip_device_get_arch_name`.
/// `gcnArchName` plus any feature suffix (e.g. `"gfx942:sramecc+:xnack-"`) is
/// comfortably under this; truncation only affects the (already-stripped)
/// suffix, never the `gfxNNNN` head.
const ARCH_NAME_BUF_LEN: usize = 256;

/// A recognized AMD GPU architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GfxTarget {
    /// RDNA2.
    Gfx1030,
    /// RDNA3.
    Gfx1100,
    /// RDNA4.
    Gfx1200,
    /// CDNA2.
    Gfx90a,
    /// CDNA3, gfx940 stepping.
    Gfx940,
    /// CDNA3, gfx942 stepping.
    Gfx942,
}

impl GfxTarget {
    /// Every target in declaration order.
    pub const ALL: [GfxTarget; 6] = [
        GfxTarget::Gfx1030,
        GfxTarget::Gfx1100,
        GfxTarget::Gfx1200,
        GfxTarget::Gfx90a,
        GfxTarget::Gfx940,
        GfxTarget::Gfx942,
    ];

    /// The canonical gfx identifier used by HIP's `--offload-arch` option.
    pub fn as_str(self) -> &'static str {
        match self {
            GfxTarget::Gfx1030 => "gfx1030",
            GfxTarget::Gfx1100 => "gfx1100",
            GfxTarget::Gfx1200 => "gfx1200",
            GfxTarget::Gfx90a => "gfx90a",
            GfxTarget::Gfx940 => "gfx940",
            GfxTarget::Gfx942 => "gfx942",
        }
    }

    /// Maps a `gcnArchName` string to a [`GfxTarget`].
    ///
    /// Any feature suffix (e.g. `":sramecc+:xnack-"`) is stripped before
    /// matching, so `"gfx942:sramecc+"` maps to [`GfxTarget::Gfx942`]. Returns
    /// `None` for a name outside [`GfxTarget::ALL`].
    pub fn from_arch_name(name: &str) -> Option<Self> {
        let head = name.split(':').next().unwrap_or(name).trim();
        GfxTarget::ALL.into_iter().find(|t| t.as_str() == head)
    }

    fn for_linked_kernels(name: &str) -> Option<Self> {
        Self::from_arch_name(name).filter(|target| target.as_str() == env!("GF2_HIP_KERNEL_ARCH"))
    }

    /// Detects the gfx target of HIP device 0; see
    /// [`detect_device`](Self::detect_device).
    ///
    /// # Errors
    ///
    /// Returns [`HipError::NoDevice`] if no device is present,
    /// [`HipError::UnsupportedArch`] for an arch outside the linked kernel target, or
    /// [`HipError::Hip`] if the underlying HIP query fails.
    pub fn detect() -> Result<Self, HipError> {
        Self::detect_device(DeviceId::default())
    }

    /// Detects the gfx target of HIP device `device_id` from its `gcnArchName`.
    ///
    /// An arch outside the linked kernel target is logged through
    /// `tracing::warn!` with the device id and arch name.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::NoDevice`] if the device count is zero,
    /// [`HipError::UnsupportedArch`] for an arch outside the linked kernel target, or
    /// [`HipError::Hip`] if the underlying HIP query fails.
    pub fn detect_device(device_id: DeviceId) -> Result<Self, HipError> {
        let mut count: i32 = 0;
        // SAFETY: `&mut count` is a valid out-pointer; the runtime writes it.
        check_hip(
            unsafe { ffi::hip_device_get_count(&mut count) },
            "hipGetDeviceCount",
        )?;
        if count <= 0 {
            return Err(HipError::NoDevice);
        }

        let arch_name = Self::query_arch_name(device_id)?;
        Self::for_linked_kernels(&arch_name).ok_or_else(|| {
            tracing::warn!(
                device_id = device_id.index(),
                gcn_arch_name = %arch_name,
                "unsupported gfx arch '{arch_name}'; falling back to CPU stage"
            );
            HipError::UnsupportedArch {
                gcn_arch_name: arch_name,
            }
        })
    }

    /// Reads the raw `gcnArchName` string of `device_id`.
    ///
    /// # Errors
    ///
    /// Returns [`HipError::Hip`] if the underlying `hipGetDeviceProperties`
    /// query fails.
    fn query_arch_name(device_id: DeviceId) -> Result<String, HipError> {
        let mut buf = [0i8; ARCH_NAME_BUF_LEN];
        // SAFETY: `buf` is a valid writable buffer of `ARCH_NAME_BUF_LEN` bytes;
        // the shim writes at most that many bytes and always NUL-terminates.
        check_hip(
            unsafe {
                ffi::hip_device_get_arch_name(
                    device_id.index(),
                    buf.as_mut_ptr().cast::<std::os::raw::c_char>(),
                    ARCH_NAME_BUF_LEN,
                )
            },
            "hipGetDeviceProperties(gcnArchName)",
        )?;
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let bytes: Vec<u8> = buf[..nul].iter().map(|&b| b as u8).collect();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_arch_name_mapping() {
        assert_eq!(
            GfxTarget::from_arch_name("gfx1030"),
            Some(GfxTarget::Gfx1030)
        );
        assert_eq!(
            GfxTarget::from_arch_name("gfx1100"),
            Some(GfxTarget::Gfx1100)
        );
        assert_eq!(
            GfxTarget::from_arch_name("gfx1200"),
            Some(GfxTarget::Gfx1200)
        );
        assert_eq!(GfxTarget::from_arch_name("gfx90a"), Some(GfxTarget::Gfx90a));
        assert_eq!(GfxTarget::from_arch_name("gfx940"), Some(GfxTarget::Gfx940));
        assert_eq!(GfxTarget::from_arch_name("gfx942"), Some(GfxTarget::Gfx942));
        assert_eq!(GfxTarget::from_arch_name("gfx908"), None);
        assert_eq!(GfxTarget::from_arch_name(""), None);
    }

    #[test]
    fn test_gfx940_vs_gfx942_distinct() {
        assert_eq!(GfxTarget::from_arch_name("gfx940"), Some(GfxTarget::Gfx940));
        assert_eq!(GfxTarget::from_arch_name("gfx942"), Some(GfxTarget::Gfx942));
        assert_ne!(
            GfxTarget::from_arch_name("gfx940"),
            GfxTarget::from_arch_name("gfx942")
        );
    }

    #[test]
    fn test_arch_name_strips_feature_suffix() {
        assert_eq!(
            GfxTarget::from_arch_name("gfx942:sramecc+:xnack-"),
            Some(GfxTarget::Gfx942)
        );
        assert_eq!(
            GfxTarget::from_arch_name("gfx90a:xnack-"),
            Some(GfxTarget::Gfx90a)
        );
        assert_eq!(
            GfxTarget::from_arch_name("gfx1030:xnack-"),
            Some(GfxTarget::Gfx1030)
        );
    }

    #[test]
    fn test_as_str_roundtrip() {
        for t in GfxTarget::ALL {
            assert!(t.as_str().starts_with("gfx"));
        }
        assert_eq!(GfxTarget::Gfx1030.as_str(), "gfx1030");
    }

    #[test]
    fn detection_matches_the_linked_kernels() {
        assert_eq!(
            GfxTarget::for_linked_kernels("gfx1030:xnack-"),
            Some(GfxTarget::Gfx1030)
        );
        assert_eq!(
            GfxTarget::for_linked_kernels("gfx942:sramecc+:xnack-"),
            None
        );
        assert_eq!(GfxTarget::for_linked_kernels("gfx908"), None);
    }

    #[cfg(feature = "hip")]
    #[test]
    fn test_detect_is_gfx1030_on_this_host() {
        match GfxTarget::detect() {
            Ok(target) => assert_eq!(
                target,
                GfxTarget::Gfx1030,
                "this CI host is a gfx1030 (RX 6950 XT)"
            ),
            Err(e) => panic!("arch detection failed on gfx1030 host: {e}"),
        }
    }
}
