//! The configuration identity a checkpoint is bound to.

use std::fmt;
use std::str::FromStr;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The hash function of a [`ConfigHash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HashAlgorithm {
    /// BLAKE3.
    Blake3,
    /// SHA-256.
    Sha256,
}

impl HashAlgorithm {
    const ALL: [Self; 2] = [Self::Blake3, Self::Sha256];

    const fn name(self) -> &'static str {
        match self {
            Self::Blake3 => "blake3",
            Self::Sha256 => "sha256",
        }
    }
}

/// The digest that binds a checkpoint to the configuration of its run.
///
/// The producer digests every input that can affect resumed results, in a
/// canonical encoding. It may exclude paths and other output-only settings
/// that cannot affect computation.
///
/// The text form, which the serde implementations use, is `<algorithm>:`
/// followed by 64 lowercase hex digits.
///
/// ```
/// use gf2_coding::checkpoint::ConfigHash;
///
/// let text = format!("sha256:{}", "0f".repeat(32));
/// assert_eq!(text.parse::<ConfigHash>().unwrap().to_string(), text);
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConfigHash {
    algorithm: HashAlgorithm,
    digest: [u8; 32],
}

impl ConfigHash {
    /// The identity of the `digest` that `algorithm` produced.
    #[must_use]
    pub const fn new(algorithm: HashAlgorithm, digest: [u8; 32]) -> Self {
        Self { algorithm, digest }
    }
}

impl fmt::Display for ConfigHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", self.algorithm.name())?;
        self.digest
            .iter()
            .try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for ConfigHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ConfigHash({self})")
    }
}

/// A text that is no [`ConfigHash`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseConfigHashError(String);

impl fmt::Display for ParseConfigHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a configuration hash", self.0)
    }
}

impl std::error::Error for ParseConfigHashError {}

fn hex_nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

fn parse(text: &str) -> Option<ConfigHash> {
    let (name, hex) = text.split_once(':')?;
    let algorithm = HashAlgorithm::ALL
        .into_iter()
        .find(|algorithm| algorithm.name() == name)?;
    let mut digest = [0u8; 32];
    let hex = hex.as_bytes();
    if hex.len() != 2 * digest.len() {
        return None;
    }
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = hex_nibble(hex[2 * index])? << 4 | hex_nibble(hex[2 * index + 1])?;
    }
    Some(ConfigHash { algorithm, digest })
}

impl FromStr for ConfigHash {
    type Err = ParseConfigHashError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse(text).ok_or_else(|| ParseConfigHashError(text.to_owned()))
    }
}

impl Serialize for ConfigHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ConfigHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_form_round_trips_for_every_algorithm() {
        let digest: [u8; 32] = std::array::from_fn(|i| (i * 9) as u8);
        for algorithm in HashAlgorithm::ALL {
            let hash = ConfigHash::new(algorithm, digest);
            assert_eq!(hash.to_string().parse(), Ok(hash));
            let json = serde_json::to_string(&hash).unwrap();
            assert_eq!(json, format!("\"{hash}\""));
            assert_eq!(serde_json::from_str::<ConfigHash>(&json).unwrap(), hash);
        }
    }

    #[test]
    fn other_texts_are_refused() {
        let hex = "ab".repeat(32);
        for text in [
            String::new(),
            hex.clone(),
            format!("md5:{hex}"),
            format!("blake3:{}", &hex[1..]),
            format!("blake3:{hex}0"),
            format!("blake3:{}", hex.to_uppercase()),
            format!("blake3:{}", "+f".repeat(32)),
            format!("blake3:{}", "é".repeat(32)),
        ] {
            assert!(text.parse::<ConfigHash>().is_err(), "{text:?}");
        }
    }
}
