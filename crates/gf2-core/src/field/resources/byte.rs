//! Byte records shared by all binary carriers, keyed by monic modulus.

#[cfg(test)]
use super::TableKind;
use super::TablePermit;
use crate::gf2m::byte_table::Gf256SplitTables;
use gf2_kernels_simd::gf256_region::SplitTable;
use std::sync::OnceLock;

/// An index includes the monic bit of a polynomial of degree at most eight.
const REGISTRY_SLOTS: usize = 1 << 9;

// The byte GEMM ABI indexes all 256 rows. For a smaller field only the first
// `order` rows and columns are reachable.
fn build_rows<const ROWS: usize>(order: usize, reduction_low: u8) -> [SplitTable; ROWS] {
    let mut tables = [SplitTable {
        low: [0; 16],
        high: [0; 16],
    }; ROWS];
    for (coefficient, table) in tables[..order].iter_mut().enumerate() {
        // The high nibble starts with coefficient · x^4. Each new basis
        // bit doubles the filled prefix by adding that monomial.
        let mut basis = coefficient as u8;
        for (nibble, len) in [
            (&mut table.low, order.min(16)),
            (&mut table.high, order / 16),
        ] {
            for width in [1, 2, 4, 8] {
                if width >= len {
                    break;
                }
                let (lower, upper) = nibble.split_at_mut(width);
                for (dst, &value) in upper.iter_mut().zip(lower.iter()) {
                    *dst = value ^ basis;
                }
                let doubled = usize::from(basis) << 1;
                basis = (if doubled & order == 0 {
                    doubled
                } else {
                    doubled ^ order ^ usize::from(reduction_low)
                }) as u8;
            }
        }
    }
    tables
}

struct ByteTables {
    products: Gf256SplitTables,
    inverses: [u8; 256],
}

impl ByteTables {
    fn new(order: usize, reduction_low: u8) -> Self {
        #[cfg(test)]
        TableKind::ByteRegistry.record(|counts| counts.build += 1);
        let products: Gf256SplitTables = build_rows(order, reduction_low);
        let mut inverses = [0; 256];
        // Nonzero elements pair with their inverses except for one. Their
        // product is one, so each inverse is the product of all other entries.
        let mut prefix = 1;
        for i in 1..order {
            inverses[i] = prefix;
            prefix = products[i].apply(prefix);
        }
        let mut suffix = 1;
        for i in (1..order).rev() {
            inverses[i] = products[usize::from(suffix)].apply(inverses[i]);
            suffix = products[i].apply(suffix);
        }
        Self { products, inverses }
    }
}

/// One lazily initialized table set per monic polynomial.
static TABLES: [OnceLock<ByteTables>; REGISTRY_SLOTS] = [const { OnceLock::new() }; REGISTRY_SLOTS];

std::thread_local! {
    // Each thread acquires the shared record once per modulus, even when
    // alternating fields. Only references live here.
    static BYTE_BINDINGS: [std::cell::OnceCell<&'static ByteTables>; REGISTRY_SLOTS] =
        const { [const { std::cell::OnceCell::new() }; REGISTRY_SLOTS] };
}

/// Whether this thread has bound the record for this monic modulus.
#[cfg(all(test, feature = "parallel"))]
pub(super) fn byte_table_bound<C: crate::gf2m::Gf2mWideConfig<1>>() -> bool {
    (2..=8).contains(&C::M)
        && BYTE_BINDINGS.with(|slots| slots[monic_key(C::M, C::MODULUS[0] as u8)].get().is_some())
}

/// Includes the leading bit so degrees sharing a modulus tail use distinct tables.
#[inline]
fn monic_key(degree: usize, reduction_low: u8) -> usize {
    (1 << degree) | usize::from(reduction_low)
}

impl TablePermit {
    /// Builds the nibble tables for a quartic panel.
    #[cfg(not(verify_lean))]
    pub(crate) fn quartic_split(&self, reduction_low: u8) -> [SplitTable; 16] {
        #[cfg(test)]
        TableKind::QuarticSplit.record(|counts| counts.build += 1);
        build_rows(16, reduction_low)
    }

    #[inline]
    fn bound_tables(&self, degree: usize, reduction_low: u8) -> &'static ByteTables {
        #[cfg(test)]
        TableKind::ByteBinding.record(|counts| counts.local += 1);
        BYTE_BINDINGS.with(|slots| {
            *slots[monic_key(degree, reduction_low)]
                .get_or_init(|| self.byte_tables(degree, reduction_low))
        })
    }

    #[inline]
    pub(crate) fn bound_inverses(&self, degree: usize, reduction_low: u8) -> &'static [u8; 256] {
        &self.bound_tables(degree, reduction_low).inverses
    }

    #[inline]
    pub(crate) fn bound_products(
        &self,
        degree: usize,
        reduction_low: u8,
    ) -> &'static Gf256SplitTables {
        &self.bound_tables(degree, reduction_low).products
    }

    #[inline]
    fn byte_tables(&self, degree: usize, reduction_low: u8) -> &'static ByteTables {
        let slot = &TABLES[monic_key(degree, reduction_low)];
        #[cfg(test)]
        TableKind::ByteRegistry.record(|counts| {
            counts.published += 1;
            counts.slow += usize::from(slot.get().is_none());
        });
        #[cfg(test)]
        TableKind::ByteRegistry.record_lock(slot.get().is_none());
        slot.get_or_init(|| ByteTables::new(1 << degree, reduction_low))
    }

    #[inline]
    pub(crate) fn byte_products(
        &self,
        degree: usize,
        reduction_low: u8,
    ) -> &'static Gf256SplitTables {
        &self.byte_tables(degree, reduction_low).products
    }
}
