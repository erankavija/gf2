//! Gray square-QAM bit-to-symbol mapper.

use super::{BatchMapper, DefaultScalar, GrayQamSpecError, ModemScalar, ModemSpec, ModemView};

/// Bit-to-symbol mapper for BPSK and Gray square-QAM of orders 4, 16, 64
/// and 256.
///
/// Splits each MSB-first label into I and Q half-labels and indexes a
/// cached Gray-PAM level table once per axis.
#[derive(Clone)]
pub struct GrayQamMapper<S: ModemScalar> {
    spec: ModemSpec<S>,
    /// Cached Gray-PAM-label → post-normalization level lookup.
    ///
    /// Length is `1 << m_half` for QAM (`m_half >= 1`). For BPSK the table
    /// is `[+1*scale, -1*scale]` (`scale == 1`) indexed by the raw bit.
    pam_levels: Vec<S>,
    /// Total bits per symbol (`log2(order)`).
    m_total: u8,
    /// Half bits per symbol for QAM (`m_total / 2`); `0` for BPSK.
    m_half: u8,
    /// Low-bit mask `(1 << m_half) - 1`; unused for BPSK.
    mask_half: u16,
    /// `true` iff this mapper was built from the BPSK preset.
    is_bpsk: bool,
}

impl<S: ModemScalar> std::fmt::Debug for GrayQamMapper<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrayQamMapper")
            .field("spec", &self.spec)
            .field("is_bpsk", &self.is_bpsk)
            .finish_non_exhaustive()
    }
}

impl GrayQamMapper<DefaultScalar> {
    /// Constructs the default-scalar (`f32`) mapper for a supported order;
    /// `order = 2` selects BPSK.
    ///
    /// # Errors
    ///
    /// Returns [`GrayQamSpecError::Order`] if `order` is not one of
    /// `2, 4, 16, 64, 256`.
    pub fn from_preset_order(order: usize) -> Result<Self, GrayQamSpecError> {
        Self::from_preset_order_with_scalar(order)
    }
}

impl<S: ModemScalar> GrayQamMapper<S> {
    /// Scalar-generic companion of [`GrayQamMapper::from_preset_order`].
    ///
    /// # Errors
    ///
    /// Returns [`GrayQamSpecError::Order`] if `order` is not one of
    /// `2, 4, 16, 64, 256`.
    pub fn from_preset_order_with_scalar(order: usize) -> Result<Self, GrayQamSpecError> {
        Self::from_spec(ModemSpec::<S>::gray_square_qam_with_scalar(order)?)
    }

    /// Builds a mapper from a caller-supplied [`ModemSpec`], stored verbatim
    /// so its normalization and analysis metadata reach
    /// [`BatchMapper::spec`].
    ///
    /// # Errors
    ///
    /// Returns a [`GrayQamSpecError`] if `spec` does not match the BPSK / Gray
    /// square-QAM preset layout: `bits_per_symbol` outside `{1, 2, 4, 6, 8}`,
    /// non-preset bit channels or capabilities, or a point off its Gray-PAM
    /// level.
    pub fn from_spec(spec: ModemSpec<S>) -> Result<Self, GrayQamSpecError> {
        super::presets::check_gray_square_qam_spec(&spec.view())?;
        let m_total = spec.bits_per_symbol();
        let is_bpsk = m_total == 1;
        let (m_half, mask_half) = if is_bpsk {
            (0u8, 0u16)
        } else {
            let m_half = m_total / 2;
            (m_half, (1u16 << m_half) - 1)
        };

        let pam_levels: Vec<S> = super::presets::gray_pam_levels::<S>(m_total);

        Ok(Self {
            spec,
            pam_levels,
            m_total,
            m_half,
            mask_half,
            is_bpsk,
        })
    }

    /// Post-normalization Gray-PAM level table shared by the I and Q axes,
    /// indexed by the raw Gray-PAM axis label: `1 << (m / 2)` entries for
    /// QAM, `2` for BPSK.
    #[inline]
    pub fn pam_levels(&self) -> &[S] {
        &self.pam_levels
    }
}

impl<S: ModemScalar> BatchMapper<S> for GrayQamMapper<S> {
    #[inline]
    fn spec(&self) -> ModemView<'_, S> {
        self.spec.view()
    }

    fn map_bits(&self, bits: &[bool], out_i: &mut [S], out_q: &mut [S]) {
        let m = self.m_total as usize;
        let num_symbols = super::bit_pack::check_batch_lengths(
            "GrayQamMapper::map_bits",
            self.m_total,
            bits.len(),
            out_i.len(),
            out_q.len(),
        );

        if self.is_bpsk {
            for k in 0..num_symbols {
                let b = bits[k] as usize;
                out_i[k] = self.pam_levels[b];
                out_q[k] = S::zero();
            }
            return;
        }

        let m_half = self.m_half;
        let mask_half = self.mask_half;
        for k in 0..num_symbols {
            let base = k * m;
            let label = super::bit_pack::pack_label_msb_first(&bits[base..base + m]);
            let i_label = ((label >> m_half) & mask_half) as usize;
            let q_label = (label & mask_half) as usize;
            out_i[k] = self.pam_levels[i_label];
            out_q[k] = self.pam_levels[q_label];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bit_pack::unpack_label_msb_first as bits_msb_first;
    use super::*;
    use crate::modem::{BatchMapper, ModemSpec};
    use proptest::prelude::*;

    fn all_orders() -> [usize; 5] {
        [2, 4, 16, 64, 256]
    }

    #[test]
    fn test_map_bits_roundtrip_vs_preset_all_orders() {
        for order in all_orders() {
            let mapper = GrayQamMapper::from_preset_order(order).unwrap();
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            let view = spec.view();
            let m = view.bits_per_symbol();
            for label in 0u16..(order as u16) {
                let bits = bits_msb_first(label, m);
                let mut oi = [0.0_f32; 1];
                let mut oq = [0.0_f32; 1];
                mapper.map_bits(&bits, &mut oi, &mut oq);
                let idx = view
                    .labels()
                    .iter()
                    .position(|l| l.bits == label)
                    .expect("label present");
                let expected = view.point(idx);
                assert!(
                    (oi[0] - expected.i).abs() < 1e-6,
                    "order {order} label {label} I: got {} want {}",
                    oi[0],
                    expected.i
                );
                assert!(
                    (oq[0] - expected.q).abs() < 1e-6,
                    "order {order} label {label} Q: got {} want {}",
                    oq[0],
                    expected.q
                );
            }
        }
    }

    #[test]
    fn a_spec_outside_the_presets_is_rejected() {
        use crate::modem::{LabelWord, ModemSpecBuilder, Normalization, SymbolPoint};
        let ring = (0..8u8).map(|k| {
            let theta = f32::from(k) * std::f32::consts::FRAC_PI_4;
            SymbolPoint::new(theta.cos(), theta.sin())
        });
        let psk8 = ModemSpecBuilder::<f32>::new()
            .bits_per_symbol(3)
            .points(ring.collect())
            .labels((0..8).map(|bits| LabelWord::new(bits, 3)).collect())
            .normalization(Normalization::UnitAverageSymbolEnergy)
            .build();
        assert_eq!(
            GrayQamMapper::from_spec(psk8).err(),
            Some(GrayQamSpecError::BitsPerSymbol { bits_per_symbol: 3 })
        );
    }

    #[test]
    fn test_map_bits_qpsk_matches_unit_delta() {
        let mapper = GrayQamMapper::from_preset_order(4).unwrap();
        let delta = (0.5_f64).sqrt() as f32;
        // (bits_MSB_first, expected_I, expected_Q)
        let cases = [
            ([false, false], delta, delta),
            ([false, true], delta, -delta),
            ([true, false], -delta, delta),
            ([true, true], -delta, -delta),
        ];
        for (bits, want_i, want_q) in cases {
            let mut oi = [0.0_f32; 1];
            let mut oq = [0.0_f32; 1];
            mapper.map_bits(&bits, &mut oi, &mut oq);
            assert!(
                (oi[0] - want_i).abs() < 1e-6,
                "QPSK I for {bits:?}: got {} want {want_i}",
                oi[0]
            );
            assert!(
                (oq[0] - want_q).abs() < 1e-6,
                "QPSK Q for {bits:?}: got {} want {want_q}",
                oq[0]
            );
        }
    }

    #[test]
    fn test_map_bits_bpsk_single_axis() {
        let mapper = GrayQamMapper::from_preset_order(2).unwrap();
        let bits = [false, true];
        let mut oi = [0.0_f32; 2];
        let mut oq = [0.0_f32; 2];
        mapper.map_bits(&bits, &mut oi, &mut oq);
        assert!((oi[0] - 1.0).abs() < 1e-6);
        assert!((oi[1] + 1.0).abs() < 1e-6);
        assert_eq!(oq[0], 0.0);
        assert_eq!(oq[1], 0.0);
    }

    #[test]
    fn an_order_without_a_preset_is_an_error() {
        for order in [8, 1024] {
            let expected = Some(GrayQamSpecError::Order { order });
            assert_eq!(GrayQamMapper::from_preset_order(order).err(), expected);
            assert_eq!(
                GrayQamMapper::<f64>::from_preset_order_with_scalar(order).err(),
                expected
            );
        }
    }

    #[test]
    #[should_panic(expected = "is not a multiple of bits_per_symbol")]
    fn test_map_bits_bits_length_mismatch_panics() {
        let mapper = GrayQamMapper::from_preset_order(16).unwrap();
        let bits = vec![false; 5]; // not multiple of 4
        let mut oi = vec![0.0_f32; 1];
        let mut oq = vec![0.0_f32; 1];
        mapper.map_bits(&bits, &mut oi, &mut oq);
    }

    #[test]
    #[should_panic(expected = "out_i length")]
    fn test_map_bits_out_i_length_mismatch_panics() {
        let mapper = GrayQamMapper::from_preset_order(16).unwrap();
        let bits = vec![false; 8]; // 2 symbols
        let mut oi = vec![0.0_f32; 1];
        let mut oq = vec![0.0_f32; 2];
        mapper.map_bits(&bits, &mut oi, &mut oq);
    }

    #[test]
    #[should_panic(expected = "out_q length")]
    fn test_map_bits_out_q_length_mismatch_panics() {
        let mapper = GrayQamMapper::from_preset_order(16).unwrap();
        let bits = vec![false; 8]; // 2 symbols
        let mut oi = vec![0.0_f32; 2];
        let mut oq = vec![0.0_f32; 1];
        mapper.map_bits(&bits, &mut oi, &mut oq);
    }

    #[test]
    fn test_map_bits_f64_scalar_generic() {
        let mapper: GrayQamMapper<f64> =
            GrayQamMapper::<f64>::from_preset_order_with_scalar(64).unwrap();
        let spec: ModemSpec<f64> = ModemSpec::<f64>::gray_square_qam_with_scalar(64).unwrap();
        let view = spec.view();
        let m = view.bits_per_symbol();
        for label in 0u16..64u16 {
            let bits = bits_msb_first(label, m);
            let mut oi = [0.0_f64; 1];
            let mut oq = [0.0_f64; 1];
            mapper.map_bits(&bits, &mut oi, &mut oq);
            let idx = view
                .labels()
                .iter()
                .position(|l| l.bits == label)
                .expect("label present");
            let expected = view.point(idx);
            assert!((oi[0] - expected.i).abs() < 1e-12);
            assert!((oq[0] - expected.q).abs() < 1e-12);
        }
    }

    proptest! {
        #[test]
        fn test_map_bits_random_matches_preset(
            order_idx in 0usize..5,
            num_symbols in 0usize..64,
            seed in any::<u64>(),
        ) {
            let order = all_orders()[order_idx];
            let mapper = GrayQamMapper::from_preset_order(order).unwrap();
            let spec = ModemSpec::gray_square_qam(order).unwrap();
            let view = spec.view();
            let m = view.bits_per_symbol() as usize;

            let mut rng = super::super::test_oracle::Lcg::new(seed | 1);
            let mut bits = Vec::with_capacity(num_symbols * m);
            for _ in 0..(num_symbols * m) {
                bits.push((rng.next_u64() >> 63) & 1 == 1);
            }
            let mut oi = vec![0.0_f32; num_symbols];
            let mut oq = vec![0.0_f32; num_symbols];
            mapper.map_bits(&bits, &mut oi, &mut oq);

            for k in 0..num_symbols {
                let label = super::super::bit_pack::pack_label_msb_first(
                    &bits[k * m..(k + 1) * m],
                );
                let idx = view
                    .labels()
                    .iter()
                    .position(|l| l.bits == label)
                    .expect("label present");
                let expected = view.point(idx);
                prop_assert!((oi[k] - expected.i).abs() < 1e-6);
                prop_assert!((oq[k] - expected.q).abs() < 1e-6);
            }
        }
    }
}
