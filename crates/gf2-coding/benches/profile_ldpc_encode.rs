//! Profiling harness for LDPC encoding.

use gf2_coding::ldpc::{LdpcCode, LdpcEncoder};
use gf2_coding::traits::block::BlockEncoder;
use gf2_core::BitVec;

fn main() {
    let code = LdpcCode::dvb_t2_normal(gf2_coding::CodeRate::Rate1_2);
    let encoder = LdpcEncoder::new(code).unwrap();

    let k = gf2_coding::traits::block::BlockCode::k(&encoder);
    let message = BitVec::zeros(k);

    for _ in 0..1000 {
        let _encoded = encoder.encode(&message).unwrap();
    }
}
