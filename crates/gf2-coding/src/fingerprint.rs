use gf2_core::field::extension::FieldId;
use std::fmt;

/// Content identity compared by code workspaces and encoding caches.
///
/// The fingerprint catches caller mistakes involving a different code.
/// Its hexadecimal representation identifies a cached code on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CodeFingerprint(u64);

impl CodeFingerprint {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    pub(crate) fn mix(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x0000_0100_0000_01b3);
    }
    pub(crate) fn coordinates(&mut self, values: &[u64]) {
        self.mix(values.len() as u64);
        for &value in values {
            self.mix(value);
        }
    }

    pub(crate) fn field(&mut self, id: &FieldId) {
        self.mix(id.characteristic());
        self.mix(id.degree() as u64);
        let mut node = Some(id);
        while let Some(current) = node {
            if let Some(modulus) = current.modulus() {
                self.coordinates(modulus.coefficients());
            }
            node = current.base();
        }
    }
    /// Reads the fixed-width hexadecimal representation used on disk.
    pub(crate) fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 16 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(hex, 16).ok().map(Self)
    }
}

impl fmt::LowerHex for CodeFingerprint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, formatter)
    }
}

#[cfg(test)]
pub(crate) fn assert_fingerprint_contract<C>(
    same: impl Fn() -> C,
    different: C,
    fingerprint: impl Fn(&C) -> CodeFingerprint,
) {
    let first = fingerprint(&same());
    assert_eq!(first, fingerprint(&same()), "independently built twins");
    assert_ne!(first, fingerprint(&different), "different content");
}
