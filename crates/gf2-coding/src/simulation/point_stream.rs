//! The identity of an SNR point and the random streams of its frames.

use crate::EbN0Db;
use rand::rngs::StdRng;
use rand::SeedableRng;

/// Names the derivation in [`PointStream::frame_rng`]. A change to the
/// derivation changes the tag, which also invalidates stored checkpoints. A
/// result CSV records the seed and not the tag, so such a change must also
/// make existing CSV files unacceptable, for example by a new header.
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
    /// The streams of the point at `eb_n0_db` under the base seed `seed`.
    pub fn new(seed: u64, eb_n0_db: EbN0Db) -> Self {
        Self {
            seed,
            point: eb_n0_db.into(),
        }
    }

    /// The generator of frame `frame`, which supplies its message bits and
    /// then its channel noise.
    ///
    /// The 32-byte key of the generator is the base seed, the bits of the
    /// [`PointId`], the frame index and a constant scheme tag, eight
    /// little-endian bytes each. Distinct frames thus have distinct keys.
    pub fn frame_rng(&self, frame: usize) -> StdRng {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&self.seed.to_le_bytes());
        key[8..16].copy_from_slice(&self.point.0.to_le_bytes());
        key[16..24].copy_from_slice(&(frame as u64).to_le_bytes());
        key[24..].copy_from_slice(&STREAM_SCHEME);
        StdRng::from_seed(key)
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
    fn frame_stream_has_the_pinned_key() {
        // Seed, bits of 1.3, frame 42, scheme tag.
        let key = [
            0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01, 0xcd, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
            0xf4, 0x3f, 0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x67, 0x66, 0x32, 0x70,
            0x74, 0x2d, 0x30, 0x31,
        ];
        let stream = PointStream::new(0x0123_4567_89AB_CDEF, EbN0Db(1.3));
        assert_eq!(stream.frame_rng(42), StdRng::from_seed(key));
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
