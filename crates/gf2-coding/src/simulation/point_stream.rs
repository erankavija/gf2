//! The identity of an SNR point and the random streams of its frames.

use crate::{EbN0Db, EsN0Db};
use rand::rngs::StdRng;
use rand::SeedableRng;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

/// The derivation of [`PointStream::frame_rng`]. Its tag also invalidates
/// stored checkpoints. A result CSV records the seed and not the tag, so a
/// changed derivation must also make existing CSV files unacceptable, for
/// example by a new header.
pub(super) const STREAM_SCHEME: StreamScheme = StreamScheme::new(*b"gf2pt-01");

/// Identity of an SNR point: its value in dB in a canonical exact form.
///
/// `Db` is the unit of the value, [`EbN0Db`] or [`EsN0Db`]. Identities of
/// different units are different types and do not compare.
///
/// The form is the IEEE 754 binary64 bit pattern of the value, with -0 stored
/// as +0 and every NaN as one NaN. Two points are equal exactly when their
/// `f64` values are: 1.3 and 1.30 parse to one value, and nothing is rounded.
/// Both units print the shortest decimal that parses back to its value, so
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
///
/// ```compile_fail,E0308
/// use gf2_coding::{simulation::PointId, EbN0Db, EsN0Db};
///
/// assert_ne!(PointId::from(EbN0Db(1.3)), PointId::from(EsN0Db(1.3)));
/// ```
pub struct PointId<Db>(u64, PhantomData<fn() -> Db>);

impl<Db> PointId<Db> {
    fn canonical(db: f64) -> Self {
        let canonical = if db.is_nan() {
            f64::NAN
        } else if db == 0.0 {
            0.0
        } else {
            db
        };
        Self(canonical.to_bits(), PhantomData)
    }

    /// The canonical bit pattern.
    pub fn to_bits(self) -> u64 {
        self.0
    }
}

impl From<EbN0Db> for PointId<EbN0Db> {
    fn from(EbN0Db(db): EbN0Db) -> Self {
        Self::canonical(db)
    }
}

impl From<EsN0Db> for PointId<EsN0Db> {
    fn from(EsN0Db(db): EsN0Db) -> Self {
        Self::canonical(db)
    }
}

// Derived impls would require the same traits of the unit, and `EbN0Db` and
// `EsN0Db` are neither `Eq` nor `Hash`.
impl<Db> Clone for PointId<Db> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db> Copy for PointId<Db> {}

impl<Db> PartialEq for PointId<Db> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<Db> Eq for PointId<Db> {}

impl<Db> Hash for PointId<Db> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<Db> fmt::Debug for PointId<Db> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PointId")
            .field(&f64::from_bits(self.0))
            .finish()
    }
}

/// Names one derivation of random streams, so that the streams of two
/// derivations have distinct [`StreamKey`]s at equal seeds and points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamScheme([u8; 8]);

impl StreamScheme {
    /// The scheme with the given tag. A changed derivation takes a new tag.
    pub const fn new(tag: [u8; 8]) -> Self {
        Self(tag)
    }

    /// The tag.
    pub const fn to_bytes(self) -> [u8; 8] {
        self.0
    }
}

/// The 32-byte generator key of one random stream of an SNR point.
///
/// The key is the base seed, the bits of the [`PointId`], an index and the
/// tag of the [`StreamScheme`], eight little-endian bytes each. The layout is
/// injective: two keys are equal only if all four parts are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamKey([u8; 32]);

impl StreamKey {
    /// The key of stream `index` of `point` under the base seed `seed`.
    pub fn new<Db>(scheme: StreamScheme, seed: u64, point: PointId<Db>, index: u64) -> Self {
        let mut key = [0; 32];
        key[..8].copy_from_slice(&seed.to_le_bytes());
        key[8..16].copy_from_slice(&point.0.to_le_bytes());
        key[16..24].copy_from_slice(&index.to_le_bytes());
        key[24..].copy_from_slice(&scheme.0);
        Self(key)
    }

    /// The key bytes, the seed of a ChaCha generator.
    pub const fn to_bytes(self) -> [u8; 32] {
        self.0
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
    point: PointId<EbN0Db>,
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
    /// The seed of the generator is the [`StreamKey`] of the frame index under
    /// a constant scheme. Distinct frames thus have distinct keys.
    pub fn frame_rng(&self, frame: usize) -> StdRng {
        let key = StreamKey::new(STREAM_SCHEME, self.seed, self.point, frame as u64);
        StdRng::from_seed(key.to_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    fn id(db: f64) -> PointId<EbN0Db> {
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
            assert_eq!(PointId::from(EsN0Db(db)).to_bits(), id(db).to_bits());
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
