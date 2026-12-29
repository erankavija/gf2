//! Logarithms and packed prime-coordinate powers shared by extension-field products.

use crate::field::resources::{PackedPowersHome, PackedTable, Resolution, TablePermit};
#[cfg(not(verify_lean))]
use crate::field::ResolvedCoordinates;
use crate::field::{FieldId, FiniteField, PresentationCoordinates};
#[cfg(not(verify_lean))]
use crate::reference::RowStrips;

/// The permit for packed powers of `witness`'s field beside `extra` bytes the
/// operation derives from them. Declines an ineligible presentation.
pub(super) fn powers_permit<F: FiniteField>(
    coordinates: &impl PresentationCoordinates<F>,
    witness: &F,
    extra: usize,
    budget: usize,
) -> Option<TablePermit> {
    let q = usize::try_from(coordinates.small_order()?).ok()?;
    if !(2..=16).contains(&coordinates.degree()) {
        return None;
    }
    Resolution::of(witness.resource_policy()).packed_powers(q, extra, budget)
}

pub(crate) struct PackedPowers {
    /// Discrete log by radix code. Zero's entry has two forms: `zero_log()` itself
    /// when it fits `u16` (q ≤ 32,769), so a batch encoder reads every entry as a
    /// log without a sentinel test (in one count, about five fewer instructions per
    /// encoded right-hand-side element of a sparse matvec), and `u16::MAX` above
    /// that. Read entries through [`Self::log`] or [`Self::direct_logs`], which
    /// hide the form.
    logs: Vec<u16>,
    powers: Vec<u64>,
    pub(super) lanes: PackedLanes,
    pub(super) chunk: usize,
    prime: u64,
    reciprocal: u64,
    id: FieldId,
}

#[derive(Clone, Copy)]
pub(super) struct PackedLanes {
    degree: usize,
    bits: usize,
    mask: u64,
}

impl PackedLanes {
    pub(super) fn new(degree: usize) -> Self {
        let bits = u64::BITS as usize / degree;
        Self {
            degree,
            bits,
            mask: (1 << bits) - 1,
        }
    }

    pub(super) fn pack(self, digits: impl DoubleEndedIterator<Item = u64>) -> u64 {
        digits
            .rev()
            .fold(0, |acc, digit| (acc << self.bits) | digit)
    }

    #[cfg(not(verify_lean))]
    pub(super) fn fits(self, sum: u128) -> bool {
        sum <= u128::from(self.mask)
    }

    #[cfg(not(verify_lean))]
    #[inline]
    pub(super) fn lane_sum(self, packed: u64, index: usize) -> u32 {
        ((packed >> (index * self.bits)) & self.mask) as u32
    }
}

impl PackedPowers {
    /// Bytes of the logarithms and two periods of powers of a field of order `q`.
    pub(crate) fn bytes(q: usize) -> usize {
        q * size_of::<u16>() + 2 * (q - 1) * size_of::<u64>()
    }

    /// The table of `witness`'s field when its policy and the raw `budget`
    /// admit it. Admission precedes every access to stored tables.
    pub(super) fn for_field<'a, F: FiniteField>(
        coordinates: &'a impl PresentationCoordinates<F>,
        witness: &F,
        budget: usize,
    ) -> Option<PackedTable<'a>> {
        let permit = powers_permit(coordinates, witness, 0, budget)?;
        Self::permitted(coordinates, witness, &permit)
    }

    fn permitted<'a, F: FiniteField>(
        coordinates: &'a impl PresentationCoordinates<F>,
        witness: &F,
        permit: &TablePermit,
    ) -> Option<PackedTable<'a>> {
        let home = match coordinates.packed_powers_slot() {
            Some(slot) => PackedPowersHome::Handle(slot),
            None if F::zero_hint().is_some() => PackedPowersHome::Type,
            None => PackedPowersHome::Operation,
        };
        permit.packed_powers(
            home,
            || coordinates.field_id(),
            |id| Self::build(coordinates, witness, id),
        )
    }

    fn build<F: FiniteField>(
        coordinates: &impl PresentationCoordinates<F>,
        witness: &F,
        id: FieldId,
    ) -> Option<Self> {
        let degree = coordinates.degree();
        let q = coordinates.small_order()? as usize;
        let prime = coordinates.characteristic();
        // Two periods cover every nonzero exponent sum. The last entry is zero.
        let period = q - 1;
        let lanes = PackedLanes::new(degree);
        let digits = |code: u16| {
            let mut code = u64::from(code);
            std::array::from_fn::<_, 16, _>(|_| {
                let digit = code % prime;
                code /= prime;
                digit
            })
        };
        let (mut logs, exponents) = crate::gf2m::small_field_log_tables(
            q,
            |code| {
                let mut v = witness.zero_like();
                coordinates.decode(&mut v, &digits(code)[..degree]);
                v
            },
            |x| {
                coordinates
                    .encode_u16_unchecked(x)
                    .expect("generator walk stays in one field")
            },
            |a, b| a * b,
        )?;
        // Zero's log is the last power slot, 2·period − 1, when it fits u16.
        logs[0] = u16::try_from(2 * period - 1).unwrap_or(u16::MAX);
        let mut powers = Vec::with_capacity(2 * period);
        powers.extend(
            exponents
                .into_iter()
                .map(|code| lanes.pack(digits(code)[..degree].iter().copied())),
        );
        powers.extend_from_within(..period - 1);
        powers.push(0);
        Some(Self {
            logs,
            powers,
            lanes,
            prime,
            reciprocal: (1u64 << 32) / prime,
            // Allow one reduced partial sum from the previous chunk.
            chunk: usize::try_from(lanes.mask / (prime - 1) - 1).unwrap_or(usize::MAX),
            id,
        })
    }

    /// Whether logarithms under both tables are interchangeable. Separately
    /// constructed handles of one presentation build equal tables, since the
    /// identity fixes the coordinate order and with it the generator.
    #[cfg(not(verify_lean))]
    pub(super) fn encodes_like(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || self.id == other.id
    }

    #[inline]
    pub(super) fn product(&self, a: u32, b: u32) -> u64 {
        Self::product_in(&self.powers, a, b)
    }

    /// The table [`Self::product_in`] reads. A loop that stores its sums
    /// borrows it once, so that no store forces a reload of the table length.
    #[inline]
    pub(super) fn powers(&self) -> &[u64] {
        &self.powers
    }

    #[inline]
    pub(super) fn product_in(powers: &[u64], a: u32, b: u32) -> u64 {
        // Zero has an out-of-range exponent. Clamp its sum to the zero slot.
        powers[(a as usize + b as usize).min(powers.len() - 1)]
    }

    fn unpack(&self, mut packed: u64, lanes: PackedLanes, digits: &mut [u64]) {
        for digit in digits {
            let lane = packed & lanes.mask;
            // Each lane fits u32. The reciprocal underestimates its quotient by at most one.
            let rem = lane - ((lane * self.reciprocal) >> 32) * self.prime;
            *digit = if rem >= self.prime {
                rem - self.prime
            } else {
                rem
            };
            packed >>= lanes.bits;
        }
    }

    pub(super) fn reduce(&self, packed: u64) -> u64 {
        let mut digits = [0; 16];
        self.unpack(packed, self.lanes, &mut digits[..self.lanes.degree]);
        self.lanes.pack(digits[..self.lanes.degree].iter().copied())
    }

    pub(super) fn table_bytes(&self) -> usize {
        Self::bytes(self.logs.len())
    }

    pub(super) fn zero_log(&self) -> u32 {
        (self.powers.len() - 1) as u32
    }

    /// The log table when every entry, zero's included, is the log itself.
    #[cfg(not(verify_lean))]
    #[inline]
    pub(super) fn direct_logs(&self) -> Option<&[u16]> {
        (self.zero_log() <= u32::from(u16::MAX)).then_some(&self.logs)
    }

    #[inline]
    pub(super) fn log(&self, code: u16) -> u32 {
        let log = self.logs[usize::from(code)];
        if log == u16::MAX {
            self.zero_log()
        } else {
            u32::from(log)
        }
    }

    pub(super) fn power(&self, log: u32) -> u64 {
        self.powers[log as usize]
    }

    /// The nonzero pivot belongs to the field whose Schur updates hold this table.
    #[cfg(not(verify_lean))]
    pub(super) fn pivot_inverse<F: FiniteField>(
        &self,
        pivot: &F,
        codec: &impl PowerCoordinates<F>,
    ) -> Option<F> {
        let log = codec.log(self, pivot)?;
        Some(codec.element(self, self.power(self.period() - log), self.lanes))
    }

    pub(super) fn log_sum(&self, sum: u64) -> u32 {
        let mut digits = [0; 16];
        let digits = &mut digits[..self.lanes.degree];
        self.unpack(sum, self.lanes, digits);
        let code = digits
            .iter()
            .rev()
            .fold(0, |code, &digit| code * self.prime + digit);
        self.log(code as u16)
    }

    pub(super) fn period(&self) -> u32 {
        self.logs.len() as u32 - 1
    }

    pub(super) fn negate_log(&self, log: u32) -> u32 {
        if log == self.zero_log() || self.prime == 2 {
            return log;
        }
        let half = self.period() / 2;
        if log < half {
            log + half
        } else {
            log - half
        }
    }

    pub(super) fn dot(&self, mut start: u64, a: &[u32], b: &[u32]) -> u64 {
        debug_assert_eq!(a.len(), b.len());
        for (i, (aa, bb)) in a.chunks(self.chunk).zip(b.chunks(self.chunk)).enumerate() {
            if i != 0 {
                start = self.reduce(start);
            }
            for (&x, &y) in aa.iter().zip(bb) {
                start += self.product(x, y);
            }
        }
        start
    }
}

pub(super) trait PowerCoordinates<F>: Sync {
    fn presentation(&self) -> &impl PresentationCoordinates<F>;
    /// Admits the packed powers beside `extra` derived bytes under the raw
    /// `budget`. Precedes every read of a table or of its logarithms.
    fn permit(&self, extra: usize, budget: usize) -> Option<TablePermit>;
    fn permitted_tables(&self, permit: &TablePermit) -> Option<PackedTable<'_>>;
    fn tables(&self, budget: usize) -> Option<PackedTable<'_>> {
        self.permitted_tables(&self.permit(0, budget)?)
    }
    fn log(&self, tables: &PackedPowers, value: &F) -> Option<u32>;
    /// The logarithms of `values`, or `None` when one belongs to another
    /// field. The caller states in `shared` that all values share a handle,
    /// and the first then decides for all.
    #[cfg(not(verify_lean))]
    fn logs(
        &self,
        tables: &PackedPowers,
        values: &[F],
        shared: bool,
        strips: RowStrips,
    ) -> Option<Vec<u32>>
    where
        F: FiniteField,
    {
        fn collect<F: Sync>(
            strips: RowStrips,
            values: &[F],
            log: impl Fn(&F) -> Option<u32> + Sync,
        ) -> Option<Vec<u32>> {
            strips.encode(values, 1, 0, || (), |(), v| log(v))
        }
        let codec = self.presentation();
        if F::zero_hint().is_none() && shared {
            codec.encode_u16_unchecked(values.first()?)?;
            let code = |v: &F| codec.encode_u16_same_field_unchecked(v);
            return if let Some(direct) = tables.direct_logs() {
                collect(strips, values, |v| {
                    Some(u32::from(direct[usize::from(code(v))]))
                })
            } else {
                collect(strips, values, |v| Some(tables.log(code(v))))
            };
        }
        if let Some(direct) = tables.direct_logs() {
            collect(strips, values, |v| {
                let code = codec.encode_u16_unchecked(v)?;
                Some(u32::from(direct[usize::from(code)]))
            })
        } else {
            collect(strips, values, |v| self.log(tables, v))
        }
    }

    #[cfg(not(verify_lean))]
    fn fixed_element(&self, sum: u64, lanes: PackedLanes) -> F;
    fn element(&self, tables: &PackedPowers, sum: u64, lanes: PackedLanes) -> F;
    /// Decodes into `cell`, an element of this presentation, whose handle it
    /// keeps.
    #[cfg(not(verify_lean))]
    fn write_fixed(&self, cell: &mut F, sum: u64, lanes: PackedLanes);
    /// [`write_fixed`](Self::write_fixed) for every layout.
    fn write(&self, cell: &mut F, tables: &PackedPowers, sum: u64, lanes: PackedLanes);
}

#[cfg(not(verify_lean))]
pub(super) fn coordinates<F: FiniteField>(
    witness: &F,
) -> Option<ResolvedCoordinates<impl PowerCoordinates<F> + '_, impl PowerCoordinates<F> + '_>> {
    let presentation = witness.presentation_coordinates()?;
    if !presentation.admits_packed_powers() {
        return None;
    }
    Some(match presentation.resolve() {
        ResolvedCoordinates::Direct(presentation) => ResolvedCoordinates::Direct(Coordinates {
            witness,
            presentation,
        }),
        ResolvedCoordinates::FromIdentity(presentation) => {
            ResolvedCoordinates::FromIdentity(Coordinates {
                witness,
                presentation,
            })
        }
    })
}

/// Publishes the packed powers of `witness`'s field where later operations
/// find them, when its policy admits them.
#[cfg(not(verify_lean))]
pub(crate) fn prepare<F: FiniteField>(witness: &F) {
    let Some(codec) = witness.presentation_coordinates() else {
        return;
    };
    let retained = F::zero_hint().is_some() || codec.packed_powers_slot().is_some();
    if retained && codec.admits_packed_powers() {
        PackedPowers::for_field(&codec, witness, 0);
    }
}

// The two concrete converter types share a loop body. Match outside the loop.
#[cfg(not(verify_lean))]
macro_rules! with_coordinates {
    ($choice:expr, |$codec:ident| $body:expr) => {
        match $choice {
            $crate::field::ResolvedCoordinates::Direct($codec) => $body,
            $crate::field::ResolvedCoordinates::FromIdentity($codec) => $body,
        }
    };
}

#[cfg(not(verify_lean))]
pub(super) use with_coordinates;

struct Coordinates<'a, F, C> {
    witness: &'a F,
    presentation: C,
}

impl<F: FiniteField, C: PresentationCoordinates<F>> PowerCoordinates<F> for Coordinates<'_, F, C> {
    fn presentation(&self) -> &impl PresentationCoordinates<F> {
        &self.presentation
    }

    fn permit(&self, extra: usize, budget: usize) -> Option<TablePermit> {
        powers_permit(&self.presentation, self.witness, extra, budget)
    }

    fn permitted_tables(&self, permit: &TablePermit) -> Option<PackedTable<'_>> {
        PackedPowers::permitted(&self.presentation, self.witness, permit)
    }

    fn log(&self, tables: &PackedPowers, value: &F) -> Option<u32> {
        Some(tables.log(self.presentation.encode_u16_unchecked(value)?))
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn fixed_element(&self, sum: u64, lanes: PackedLanes) -> F {
        let mut result = self.witness.zero_like();
        self.write_fixed(&mut result, sum, lanes);
        result
    }

    fn element(&self, tables: &PackedPowers, sum: u64, lanes: PackedLanes) -> F {
        let mut result = self.witness.zero_like();
        self.write(&mut result, tables, sum, lanes);
        result
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn write_fixed(&self, cell: &mut F, sum: u64, lanes: PackedLanes) {
        self.presentation
            .decode_residues(cell, |i| u64::from(lanes.lane_sum(sum, i)));
    }

    #[inline]
    fn write(&self, cell: &mut F, tables: &PackedPowers, sum: u64, lanes: PackedLanes) {
        let mut digits = [0; 16];
        let digits = &mut digits[..lanes.degree];
        tables.unpack(sum, lanes, digits);
        self.presentation.decode(cell, digits);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::resources::{take_table_observations, TableCounts, TableKind};
    use crate::field::ConstField;
    use std::sync::Arc;

    #[test]
    fn cache_budget_includes_the_zero_slot_and_second_period() {
        use crate::gfpn::quotient::Gf9;
        let one = Gf9::one();
        let coordinates = one.presentation_coordinates().unwrap();
        let bytes = 9 * size_of::<u16>() + 2 * 8 * size_of::<u64>();
        for (budget, fits) in [(bytes, true), (bytes - 1, false)] {
            assert_eq!(
                PackedPowers::for_field(&coordinates, &one, budget).is_some(),
                fits
            );
        }
    }

    #[test]
    fn zero_log_form_switches_where_it_leaves_u16() {
        use crate::gfp::Fp;
        use crate::gfpn::{ExtConfig, QuadraticExt};
        // q = 181² keeps 2·period − 1 = 65,519 in u16; q = 191² needs 72,959.
        struct Below;
        impl ExtConfig for Below {
            type BaseField = Fp<181>;
            const NON_RESIDUE: Fp<181> = Fp::<181>::new(2);
        }
        struct Above;
        impl ExtConfig for Above {
            type BaseField = Fp<191>;
            const NON_RESIDUE: Fp<191> = Fp::<191>::new(190);
        }
        fn check<C: ExtConfig>(direct: bool)
        where
            QuadraticExt<C>: FiniteField + ConstField,
        {
            let one = QuadraticExt::<C>::one();
            let codec = coordinates(&one).unwrap();
            with_coordinates!(codec, |codec| {
                let tables =
                    PackedPowers::for_field(codec.presentation(), &one, usize::MAX).unwrap();
                assert_eq!(tables.direct_logs().is_some(), direct);
                let zero = one.zero_like();
                let values = [zero, one, zero, one + one];
                let batch = codec
                    .logs(&tables, &values, false, RowStrips::Serial)
                    .unwrap();
                for (value, log) in values.iter().zip(batch) {
                    assert_eq!(codec.log(&tables, value), Some(log));
                }
                assert_eq!(
                    codec.log(&tables, &one.zero_like()),
                    Some(tables.zero_log())
                );
            });
        }
        check::<Below>(true);
        check::<Above>(false);
    }

    #[test]
    fn prime_fields_take_no_table_coordinates() {
        use crate::gfp::Fp;
        let zero = Fp::<3>::zero();
        assert!(zero.presentation_coordinates().is_some());
        assert!(coordinates(&zero).is_none());
    }

    #[test]
    fn fixed_prime_coordinates_cover_admitted_geometries() {
        use crate::gfp::Fp;

        fn check<const P: u64>() {
            let zero = Fp::<P>::zero();
            let codec = zero.presentation_coordinates().unwrap();
            let decode = |digit: u32| {
                let mut value = zero;
                codec.decode_residues(&mut value, |_| u64::from(digit));
                value
            };
            assert_eq!(codec.characteristic(), P);
            for reduced in 0..P {
                let value = Fp::<P>::new(reduced);
                assert_eq!(
                    u64::from(codec.encode_u16_unchecked(&value).unwrap()),
                    value.value()
                );
                assert_eq!(decode(reduced as u32), value);
            }
            for degree in (2..=16).take_while(|&d| P.checked_pow(d).is_some_and(|q| q <= 1 << 16)) {
                let lanes = PackedLanes::new(degree as usize);
                for reduced in 0..P {
                    let lifted = reduced + (lanes.mask - reduced) / P * P;
                    let packed = (0..lanes.degree).rev().fold(0, |sum, i| {
                        (sum << lanes.bits) | if i % 2 == 0 { lifted } else { 0 }
                    });
                    for i in 0..lanes.degree {
                        let actual = decode(lanes.lane_sum(packed, i));
                        let expected = Fp::<P>::new(if i % 2 == 0 { reduced } else { 0 });
                        assert_eq!(actual, expected, "p = {P}, degree = {degree}, lane {i}");
                    }
                }
            }
        }

        macro_rules! check_primes {
            ($($p:literal),+ $(,)?) => {
                $(check::<$p>();)+
            };
        }
        // P² ≤ 2¹⁶ is necessary for a table over a proper extension.
        check_primes!(
            2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83,
            89, 97, 101, 103, 107, 109, 113, 127, 131, 137, 139, 149, 151, 157, 163, 167, 173, 179,
            181, 191, 193, 197, 199, 211, 223, 227, 229, 233, 239, 241, 251,
        );
    }

    #[test]
    fn elimination_dot_reduces_before_six_bit_lanes_carry() {
        use crate::field::matrix::{gemm_sub_into_view, FieldMatrix, RecordObservations};
        use crate::field::FieldPoly;
        use crate::gfp::Fp;
        use crate::gfpn::QuotientField;

        let mut modulus = vec![Fp::<2>::zero(); 11];
        for i in [0, 3, 10] {
            modulus[i] = Fp::one();
        }
        let field = QuotientField::new(Fp::zero(), FieldPoly::new(modulus)).unwrap();
        let x = field.indeterminate();
        let one = x.one_like();
        let zero = x.zero_like();
        for k in [0, 1, 63, 64, 65] {
            let a = FieldMatrix::new(1, k, one.clone());
            let mut b = FieldMatrix::new(k, 3, x.clone());
            for i in 0..k {
                b.set(i, 1, one.clone());
                b.set(i, 2, zero.clone());
            }
            let mut out = FieldMatrix::new(1, 3, one.clone());
            gemm_sub_into_view::<_, RecordObservations>(
                crate::reference::Routes::AUTOMATIC,
                &a.submat(.., ..),
                &b.submat(.., ..),
                out.submat_mut(.., ..),
            );
            let expected = if k % 2 == 0 {
                [one.clone(), one.clone(), one.clone()]
            } else {
                [one.clone() - &x, zero.clone(), one.clone()]
            };
            assert_eq!(out.row(0), &expected, "dot length {k}");
        }
    }

    fn quadratic<const P: u64>(
        modulus: [u64; 3],
    ) -> crate::gfpn::QuotientElement<crate::gfp::Fp<P>> {
        use crate::gfp::Fp;
        let modulus = crate::field::FieldPoly::new(modulus.map(Fp::<P>::new).to_vec());
        crate::gfpn::QuotientField::new(Fp::zero(), modulus)
            .unwrap()
            .indeterminate()
    }

    /// The retained table of a runtime field.
    fn retained<F: FiniteField>(witness: &F) -> Arc<PackedPowers> {
        let table = with_coordinates!(coordinates(witness).unwrap(), |codec| codec
            .tables(0)
            .map(PackedTable::retain));
        match table {
            Some(PackedTable::Owned(table)) => table,
            _ => panic!("a runtime handle publishes its table"),
        }
    }

    fn drain() -> TableCounts {
        take_table_observations()[TableKind::PackedPowers]
    }

    #[test]
    fn a_runtime_table_lives_with_its_handle() {
        use crate::field::panel_gemm::release_thread_scratch;
        let x = quadratic::<11>([7, 1, 1]);
        drain();
        let first = retained(&x);
        let cold = TableCounts {
            published: 1,
            slow: 1,
            build: 1,
            lock: 1,
            clones: 1,
            ..Default::default()
        };
        assert_eq!(drain(), cold);
        // No thread pin keeps the table, so releasing scratch changes nothing.
        release_thread_scratch();
        let other = x.one_like();
        assert!(Arc::ptr_eq(&first, &retained(&other)));
        let warm = TableCounts {
            published: 1,
            clones: 1,
            ..Default::default()
        };
        assert_eq!(drain(), warm);
        assert_eq!(Arc::strong_count(&first), 2);
        // An operation borrows the table.
        with_coordinates!(coordinates(&other).unwrap(), |codec| {
            let table = codec.tables(0).unwrap();
            assert!(std::ptr::eq(&*table, &*first));
            assert_eq!(Arc::strong_count(&first), 2);
        });
        let borrowed = TableCounts {
            published: 1,
            ..Default::default()
        };
        assert_eq!(drain(), borrowed);

        // An equal field with its own handle builds an equal encoding.
        let twin = quadratic::<11>([7, 1, 1]);
        let second = retained(&twin);
        assert_eq!(drain(), cold);
        assert!(!Arc::ptr_eq(&first, &second) && first.encodes_like(&second));
        assert_eq!((&first.logs, &first.powers), (&second.logs, &second.powers));
        // Another presentation of the same order has other logarithms.
        let foreign = retained(&quadratic::<11>([1, 0, 1]));
        assert!(!first.encodes_like(&foreign));
        assert_ne!(first.logs, foreign.logs);

        let released = Arc::downgrade(&first);
        drop((first, x));
        assert!(released.upgrade().is_some());
        drop(other);
        assert!(released.upgrade().is_none());
    }

    #[test]
    fn a_declined_admission_is_not_recorded() {
        let x = quadratic::<13>([8, 2, 1]);
        let codec = x.presentation_coordinates().unwrap();
        drain();
        assert!(PackedPowers::for_field(&codec, &x, 1).is_none());
        assert_eq!(drain(), TableCounts::default());
        assert!(PackedPowers::for_field(&codec, &x, usize::MAX).is_some());
        assert_eq!(drain().build, 1);
        // A published table does not bypass a later refusal.
        assert!(PackedPowers::for_field(&codec, &x, 1).is_none());
        assert_eq!(drain(), TableCounts::default());
    }

    #[test]
    fn a_reducible_declaration_is_searched_once() {
        use crate::gfp::Fp;
        use crate::gfpn::{ConstQuotient, ConstQuotientConfig};
        // x² over GF(3): no element generates eight nonzero powers.
        struct Reducible;
        impl ConstQuotientConfig<2> for Reducible {
            type BaseField = Fp<3>;
            const MODULUS: [Fp<3>; 2] = [Fp::new(0), Fp::new(0)];
        }
        let one = ConstQuotient::<2, Reducible>::one();
        drain();
        for build in [1, 0] {
            with_coordinates!(coordinates(&one).unwrap(), |codec| {
                assert!(codec.tables(0).is_none())
            });
            assert_eq!(drain().build, build);
        }
    }

    #[test]
    fn a_runtime_carrier_without_a_slot_builds_per_operation() {
        // The codec of a runtime quotient with its slot hidden.
        struct Slotless<C>(C);
        impl<F, C: PresentationCoordinates<F>> PresentationCoordinates<F> for Slotless<C> {
            fn field_id(&self) -> FieldId {
                self.0.field_id()
            }
            fn encode(&self, value: &F, digits: &mut [u64]) -> Option<()> {
                self.0.encode(value, digits)
            }
            fn decode_residues(&self, value: &mut F, digit: impl Fn(usize) -> u64) {
                self.0.decode_residues(value, digit)
            }
        }
        let x = quadratic::<17>([3, 1, 1]);
        let codec = Slotless(x.presentation_coordinates().unwrap());
        drain();
        for _ in 0..2 {
            let table = PackedPowers::for_field(&codec, &x, 0).unwrap();
            assert!(matches!(&table, PackedTable::Owned(t) if Arc::strong_count(t) == 1));
            let counts = drain();
            assert_eq!((counts.published, counts.build), (0, 1));
        }
    }

    #[test]
    fn dense_handles_use_the_shared_table() {
        use crate::gfpn::quotient::Gf9;
        let one = Gf9::one();
        drain();
        let mut basis =
            Gf9::try_make_basis_reducer(crate::reference::Routes::AUTOMATIC, 2).unwrap();
        basis.push_col(&[one, one]);
        let basis_used = drain().published;
        let mut chain =
            Gf9::try_make_chain_poly_arith(crate::reference::Routes::AUTOMATIC, 2).unwrap();
        chain.push_one();
        let mut buf = chain.alloc_buf(1);
        chain.shift_x_last_into(&mut buf);
        chain.sub_scaled_into(&mut buf, &one, 0);
        chain.push_buf(&buf);
        assert_eq!((basis_used, drain().published), (1, 1));
    }
}
