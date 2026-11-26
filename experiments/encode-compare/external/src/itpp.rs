//! Equal-shape W1 control: IT++ chooses its own primitive polynomial.

use encode_compare::cutover::harness::{Arm, Cell, Prepared, Workload};

pub(super) struct Itpp;

#[cfg(gf2_itpp)]
mod enabled {
    use encode_compare::cutover::harness::{digest, Config, ConfigurationLabel};
    use std::ffi::c_void;

    extern "C" {
        fn gf2_itpp_bch_new(n: i32, t: i32, k: i32, batch: i32, bits: *const u8) -> *mut c_void;
        fn gf2_itpp_bch_encode(handle: *mut c_void) -> i32;
        fn gf2_itpp_bch_output(handle: *mut c_void, bits: *mut u8);
        fn gf2_itpp_bch_free(handle: *mut c_void);
    }

    pub(super) struct ItppConfig {
        handle: *mut c_void,
        batch: usize,
        n: usize,
    }

    impl ItppConfig {
        pub(super) fn new(cell: &super::Cell, messages: &[Vec<u64>]) -> Option<Self> {
            let k = cell.row.k;
            let bits: Vec<u8> = messages
                .iter()
                .flat_map(|words| (0..k).map(move |i| ((words[i / 64] >> (i % 64)) & 1) as u8))
                .collect();
            // SAFETY: bits holds batch * k entries; the shim copies them and
            // returns either null or a uniquely owned encoder of this shape.
            let handle = unsafe {
                gf2_itpp_bch_new(
                    cell.row.n as i32,
                    cell.row.t as i32,
                    k as i32,
                    cell.batch as i32,
                    bits.as_ptr(),
                )
            };
            (!handle.is_null()).then_some(Self {
                handle,
                batch: cell.batch,
                n: cell.row.n,
            })
        }
    }

    impl Config for ItppConfig {
        fn label(&self) -> ConfigurationLabel {
            "BCH::encode systematic native batch (equal shape)".into()
        }

        fn call(&mut self) {
            // SAFETY: the uniquely owned handle remains live until drop.
            assert_eq!(
                unsafe { gf2_itpp_bch_encode(self.handle) },
                0,
                "IT++ encode failed"
            );
        }

        fn output_digest(&mut self) -> u64 {
            let mut bits = vec![0u8; self.batch * self.n];
            // SAFETY: bits has batch * n entries, the encoder's output size.
            unsafe { gf2_itpp_bch_output(self.handle, bits.as_mut_ptr()) };
            let words = self.n.div_ceil(64);
            let mut packed = vec![0u64; self.batch * words];
            for (frame, codeword) in bits.chunks(self.n).enumerate() {
                for (i, &value) in codeword.iter().enumerate() {
                    packed[frame * words + i / 64] |= u64::from(value) << (i % 64);
                }
            }
            digest(self.batch, self.n, packed.chunks(words))
        }
    }

    impl Drop for ItppConfig {
        fn drop(&mut self) {
            // SAFETY: this handle is owned and freed exactly once.
            unsafe { gf2_itpp_bch_free(self.handle) }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use encode_compare::cutover::harness::{messages, Cell, Workload, ROWS};

        #[test]
        fn native_batch_preserves_systematic_messages_and_frame_boundaries() {
            for row in ROWS.iter().filter(|row| row.dvb.is_none()) {
                for batch in [1, 16] {
                    let cell = Cell {
                        workload: Workload::W1,
                        row,
                        batch,
                    };
                    let messages = messages(row, batch);
                    let mut config = ItppConfig::new(&cell, &messages).unwrap();
                    config.call();
                    let mut output = vec![0u8; batch * row.n];
                    // SAFETY: output has the encoder's batch * n entries.
                    unsafe { gf2_itpp_bch_output(config.handle, output.as_mut_ptr()) };
                    for (message, codeword) in messages.iter().zip(output.chunks(row.n)) {
                        for (i, &value) in codeword[..row.k].iter().enumerate() {
                            assert_eq!(u64::from(value), (message[i / 64] >> (i % 64)) & 1);
                        }
                    }
                }
            }
        }
    }
}

impl Arm for Itpp {
    fn role(&self) -> &'static str {
        "external"
    }

    fn name(&self) -> String {
        "IT++ 4.3.1".to_owned()
    }

    fn configs<'a>(&'a self, cell: &Cell, _messages: &'a [Vec<u64>]) -> Vec<Prepared<'a>> {
        let skip = |reason: &str| vec![Err(("BCH::encode".into(), reason.to_owned()))];
        if cell.workload != Workload::W1 {
            return skip("IT++ survey arm has no W2 materialization route");
        }
        if !(cell.row.n + 1).is_power_of_two() {
            return skip("IT++ requires a primitive length; shortened row unsupported");
        }
        #[cfg(gf2_itpp)]
        {
            match enabled::ItppConfig::new(cell, _messages) {
                Some(config) => vec![Ok(Box::new(config))],
                None => skip("IT++ rejects the code or derives another k"),
            }
        }
        #[cfg(not(gf2_itpp))]
        skip("built without GF2_ITPP_ROOT")
    }
}
