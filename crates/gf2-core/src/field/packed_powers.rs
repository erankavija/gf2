//! Logarithms and packed prime-coordinate powers shared by extension-field products.

#[cfg(not(verify_lean))]
use crate::field::ResolvedCoordinates;
use crate::field::{FieldId, FiniteField, PresentationCoordinates};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[cfg(test)]
thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static TABLE_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Consumers and thread workspaces own the tables. The map finds a live one for
// an equal presentation, so equal fields share a table while any owner lives;
// a table's drop removes its entry.
static LIVE: OnceLock<Mutex<HashMap<FieldId, Weak<PackedPowers>>>> = OnceLock::new();

/// Runs `inspect` on the registry of live tables.
#[cfg(test)]
fn with_registry<R>(inspect: impl FnOnce(&HashMap<FieldId, Weak<PackedPowers>>) -> R) -> R {
    inspect(&LIVE.get_or_init(Mutex::default).lock().unwrap())
}

pub(super) struct PackedPowers {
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

impl Drop for PackedPowers {
    fn drop(&mut self) {
        // A poisoned registry is left as it is: a panic here could abort.
        let Some(Ok(mut live)) = LIVE.get().map(Mutex::lock) else {
            return;
        };
        // An entry with a strong owner is a newer table for the same field.
        if live
            .get(&self.id)
            .is_some_and(|table| table.strong_count() == 0)
        {
            live.remove(&self.id);
            // Growth leaves at most about twice the length in capacity.
            // Shrinking past twice that keeps removals amortised O(1).
            if live.capacity() > 4 * live.len() {
                live.shrink_to_fit();
            }
        }
    }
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
    pub(super) fn bytes(q: usize) -> usize {
        q * size_of::<u16>() + 2 * (q - 1) * size_of::<u64>()
    }

    pub(super) fn for_field<F: FiniteField>(
        coordinates: &impl PresentationCoordinates<F>,
        witness: &F,
        budget: usize,
    ) -> Option<Arc<Self>> {
        let degree = coordinates.degree();
        let q = usize::try_from(coordinates.small_order()?).ok()?;
        if !(2..=16).contains(&degree) {
            return None;
        }
        let period = q - 1;
        // Two periods cover every nonzero exponent sum. The last entry is zero.
        if Self::bytes(q) > budget {
            return None;
        }
        #[cfg(test)]
        TABLE_REQUESTS.set(TABLE_REQUESTS.get() + 1);
        let prime = coordinates.characteristic();
        let id = coordinates.field_id();
        let mut live = LIVE.get_or_init(Mutex::default).lock().unwrap();
        if let Some(table) = live.get(&id).and_then(Weak::upgrade) {
            return Some(table);
        }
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
        let table = Self {
            logs,
            powers,
            lanes,
            prime,
            reciprocal: (1u64 << 32) / prime,
            // Allow one reduced partial sum from the previous chunk.
            chunk: usize::try_from(lanes.mask / (prime - 1) - 1).unwrap_or(usize::MAX),
            id: id.clone(),
        };
        let table = Arc::new(table);
        live.insert(id, Arc::downgrade(&table));
        Some(table)
    }

    #[inline]
    pub(super) fn product(&self, a: u32, b: u32) -> u64 {
        Self::product_in(&self.powers, a, b)
    }

    /// The table [`Self::product_in`] reads. A loop that stores its sums
    /// borrows it once, so that no store forces a reload of the table length.
    #[cfg(not(verify_lean))]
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
    pub(super) fn pivot_inverse<F: FiniteField>(&self, pivot: &F) -> Option<F> {
        let codec = Coordinates {
            witness: pivot,
            presentation: pivot.presentation_coordinates()?,
        };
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

pub(super) trait PowerCoordinates<F> {
    fn presentation(&self) -> &impl PresentationCoordinates<F>;
    fn tables(&self) -> Option<Arc<PackedPowers>>;
    fn log(&self, tables: &PackedPowers, value: &F) -> Option<u32>;
    #[cfg(not(verify_lean))]
    fn logs(&self, tables: &PackedPowers, values: &[F]) -> Option<Vec<u32>> {
        fn collect<F>(values: &[F], log: impl Fn(&F) -> Option<u32>) -> Option<Vec<u32>> {
            // Mapping the exact-length slice fills the allocation in a single pass.
            let mut compatible = true;
            let logs = values
                .iter()
                .map(|v| {
                    log(v).unwrap_or_else(|| {
                        compatible = false;
                        0
                    })
                })
                .collect();
            compatible.then_some(logs)
        }
        let codec = self.presentation();
        if let Some(direct) = tables.direct_logs() {
            collect(values, |v| {
                Some(u32::from(
                    direct[usize::from(codec.encode_u16_unchecked(v)?)],
                ))
            })
        } else {
            collect(values, |v| self.log(tables, v))
        }
    }

    #[cfg(not(verify_lean))]
    fn fixed_element(&self, sum: u64, lanes: PackedLanes) -> F;
    fn element(&self, tables: &PackedPowers, sum: u64, lanes: PackedLanes) -> F;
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

#[cfg(not(verify_lean))]
impl crate::field::panel_gemm::RetainedWorkspace for Option<Arc<PackedPowers>> {
    fn idle_buffer_bytes(&mut self) -> usize {
        self.as_ref().map_or(0, |tables| {
            // The `Arc` allocation holds two counters beside the table.
            2 * size_of::<usize>()
                + size_of::<PackedPowers>()
                + tables.logs.capacity() * size_of::<u16>()
                + tables.powers.capacity() * size_of::<u64>()
                + tables.id.heap_bytes()
        })
    }
}

struct Coordinates<'a, F, C> {
    witness: &'a F,
    presentation: C,
}

impl<F: FiniteField, C: PresentationCoordinates<F>> PowerCoordinates<F> for Coordinates<'_, F, C> {
    fn presentation(&self) -> &impl PresentationCoordinates<F> {
        &self.presentation
    }

    fn tables(&self) -> Option<Arc<PackedPowers>> {
        let tuning = crate::tuning::active();
        let tables = PackedPowers::for_field(
            &self.presentation,
            self.witness,
            tuning.extension_field().log_table_bytes(),
        )?;
        // A table no other owner keeps goes to the thread's retained
        // workspace, so later calls on the field find it live.
        #[cfg(not(verify_lean))]
        if Arc::strong_count(&tables) == 1 {
            crate::field::panel_gemm::with_retained_panels(
                tuning.gemm().panel_workspace_limit(),
                |held: &mut Option<Arc<PackedPowers>>| *held = Some(Arc::clone(&tables)),
            );
        }
        Some(tables)
    }

    fn log(&self, tables: &PackedPowers, value: &F) -> Option<u32> {
        Some(tables.log(self.presentation.encode_u16_unchecked(value)?))
    }

    #[cfg(not(verify_lean))]
    #[inline]
    fn fixed_element(&self, sum: u64, lanes: PackedLanes) -> F {
        let mut result = self.witness.zero_like();
        self.presentation
            .decode_residues(&mut result, |i| u64::from(lanes.lane_sum(sum, i)));
        result
    }

    fn element(&self, tables: &PackedPowers, sum: u64, lanes: PackedLanes) -> F {
        let mut digits = [0; 16];
        let digits = &mut digits[..lanes.degree];
        tables.unpack(sum, lanes, digits);
        let mut result = self.witness.zero_like();
        self.presentation.decode(&mut result, digits);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::ConstField;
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
                let batch = codec.logs(&tables, &values).unwrap();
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

    #[test]
    fn tables_live_with_their_consumers() {
        use crate::field::FieldPoly;
        use crate::gfp::Fp;
        use crate::gfpn::QuotientField;
        // A presentation no other test builds: x² + x + 7 over GF(11).
        let modulus = [7, 1, 1].map(Fp::<11>::new).to_vec();
        let one = QuotientField::new(Fp::new(0), FieldPoly::new(modulus))
            .unwrap()
            .indeterminate()
            .one_like();
        let codec = one.presentation_coordinates().unwrap();
        let first = PackedPowers::for_field(&codec, &one, usize::MAX).unwrap();
        let second = PackedPowers::for_field(&codec, &one, usize::MAX).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let released = Arc::downgrade(&first);
        drop((first, second));
        assert!(released.upgrade().is_none());
    }

    #[test]
    fn the_registry_releases_dropped_presentations() {
        use crate::field::panel_gemm::release_thread_scratch;
        use crate::field::FieldPoly;
        use crate::gfp::Fp;
        use crate::gfpn::QuotientField;
        let mut ids = Vec::new();
        let mut tables = Vec::new();
        // Monic quadratics x² + ax + b over GF(31) with a non-square
        // discriminant, so each is irreducible: several dozen presentations.
        let squares: Vec<u64> = (0..31).map(|x| x * x % 31).collect();
        let irreducible = (1..31)
            .flat_map(|a| (1..31).map(move |b| (a, b)))
            .filter(|&(a, b)| !squares.contains(&((a * a + 4 * (31 - b)) % 31)));
        for (a, b) in irreducible.take(48) {
            let modulus = [b, a, 1].map(Fp::<31>::new).to_vec();
            let one = QuotientField::new(Fp::new(0), FieldPoly::new(modulus))
                .unwrap()
                .indeterminate()
                .one_like();
            let codec = coordinates(&one).unwrap();
            tables.push(with_coordinates!(codec, |codec| codec.tables()).unwrap());
            ids.push(one.presentation_coordinates().unwrap().field_id());
        }
        assert_eq!(ids.len(), 48);
        drop(tables);
        release_thread_scratch();
        with_registry(|live| {
            assert!(ids.iter().all(|id| !live.contains_key(id)));
            assert!(
                live.capacity() <= 4 * live.len(),
                "{} for {}",
                live.capacity(),
                live.len()
            );
        });
    }

    #[test]
    fn the_thread_workspace_keeps_the_latest_table() {
        use crate::field::panel_gemm::release_thread_scratch;
        use crate::field::FieldPoly;
        use crate::gfp::Fp;
        use crate::gfpn::QuotientField;
        // A presentation no other test builds: x² + 2x + 8 over GF(13).
        let modulus = [8, 2, 1].map(Fp::<13>::new).to_vec();
        let one = QuotientField::new(Fp::new(0), FieldPoly::new(modulus))
            .unwrap()
            .indeterminate()
            .one_like();
        let tables = with_coordinates!(coordinates(&one).unwrap(), |codec| codec.tables());
        let held = Arc::downgrade(&tables.unwrap());
        assert!(held.upgrade().is_some());
        release_thread_scratch();
        assert!(held.upgrade().is_none());
    }

    #[test]
    fn dense_handles_use_the_shared_table() {
        use crate::gfpn::quotient::Gf9;
        let one = Gf9::one();
        let before = TABLE_REQUESTS.get();
        let mut basis =
            Gf9::try_make_basis_reducer(crate::reference::Routes::AUTOMATIC, 2).unwrap();
        basis.push_col(&[one, one]);
        let basis_used = TABLE_REQUESTS.get() > before;
        let before = TABLE_REQUESTS.get();
        let mut chain = Gf9::try_make_chain_poly_arith(2).unwrap();
        chain.push_one();
        let mut buf = chain.alloc_buf(1);
        chain.shift_x_last_into(&mut buf);
        chain.sub_scaled_into(&mut buf, &one, 0);
        chain.push_buf(&buf);
        assert_eq!((basis_used, TABLE_REQUESTS.get() > before), (true, true));
    }
}
