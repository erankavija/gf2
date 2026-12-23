//! The identity of an SNR point and the random streams of its frames.

use crate::EbN0Db;
use rand::rngs::StdRng;
use rand::SeedableRng;

/// Names the derivation in [`PointStream::frame_key`]. A change to the
/// derivation changes the tag, which also invalidates stored checkpoints.
pub(super) const STREAM_SCHEME: [u8; 8] = *b"gf2pt-01";

/// Identity of an SNR point: its Eb/N0 value in dB in a canonical exact form.
///
/// The form is the IEEE 754 binary64 bit pattern of the value, with -0 stored
/// as +0 and every NaN as one NaN. Two points are equal exactly when their
/// `f64` values are: 1.3 and 1.30 parse to one value, and nothing is rounded.
/// [`EbN0Db`] prints the shortest decimal that parses back to its value, so
/// the identity survives a CSV file.
///
/// ```
/// use gf2_coding::{simulation::PointId, EbN0Db};
///
/// let id = |text: &str| PointId::from(EbN0Db(text.parse().unwrap()));
/// assert_eq!(id("1.30"), id("1.3"));
/// assert_eq!(id("-0"), id("0"));
/// assert_ne!(id("1.3000000000000003"), id("1.3"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PointId(u64);

impl PointId {
    /// The canonical bit pattern.
    pub fn to_bits(self) -> u64 {
        self.0
    }
}

impl From<EbN0Db> for PointId {
    fn from(EbN0Db(db): EbN0Db) -> Self {
        let canonical = if db.is_nan() {
            f64::NAN
        } else if db == 0.0 {
            0.0
        } else {
            db
        };
        Self(canonical.to_bits())
    }
}

/// The random streams of one SNR point: one per frame, fixed by the base
/// seed, the point's identity and the frame index.
///
/// Every runner of [`SimulationRunner`](super::SimulationRunner) draws frame
/// `i` of a point from `frame_rng(i)`, so a point's result does not depend on
/// the other points of the sweep, their order, the worker count or a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointStream {
    seed: u64,
    point: PointId,
}

impl PointStream {
    /// The streams of `point` under the base seed `seed`.
    pub fn new(seed: u64, point: impl Into<PointId>) -> Self {
        Self {
            seed,
            point: point.into(),
        }
    }

    /// The generator of frame `frame`, which supplies its message bits and
    /// then its channel noise. Its key is [`frame_key`](Self::frame_key).
    pub fn frame_rng(&self, frame: usize) -> StdRng {
        StdRng::from_seed(self.frame_key(frame))
    }

    /// The key of frame `frame`, for a generator of another type.
    ///
    /// The 32 bytes are the base seed, the bits of the
    /// [`PointId`], the frame index and a constant scheme tag, eight
    /// little-endian bytes each. Distinct frames thus have distinct keys.
    pub fn frame_key(&self, frame: usize) -> [u8; 32] {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&self.seed.to_le_bytes());
        key[8..16].copy_from_slice(&self.point.0.to_le_bytes());
        key[16..24].copy_from_slice(&(frame as u64).to_le_bytes());
        key[24..].copy_from_slice(&STREAM_SCHEME);
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    fn id(db: f64) -> PointId {
        EbN0Db(db).into()
    }

    #[test]
    fn point_ids_are_equal_exactly_for_equal_values() {
        assert_eq!(id(-0.0), id(0.0));
        assert_eq!(id(f64::NAN), id(-f64::NAN));
        for db in [0.0, 1.3, -1.3, 1e-9, 20.0, f64::INFINITY] {
            let printed = EbN0Db(db).to_string();
            assert_eq!(id(printed.parse().unwrap()), id(db), "{printed}");
            assert_ne!(id(db), id(-db - 1.0));
            if db.is_finite() {
                assert_ne!(id(db), id(db.next_up()));
            }
        }
    }

    #[test]
    fn frame_streams_differ_by_seed_point_and_frame() {
        let word = |seed, db, frame| {
            PointStream::new(seed, EbN0Db(db))
                .frame_rng(frame)
                .gen::<u64>()
        };
        let reference = word(42, 1.3, 0);
        assert_eq!(word(42, 1.3, 0), reference);
        assert_eq!(word(42, -0.0, 5), word(42, 0.0, 5));
        for other in [
            word(43, 1.3, 0),
            word(42, 1.3f64.next_up(), 0),
            word(42, 1.3, 1),
        ] {
            assert_ne!(other, reference);
        }
    }
}
