//! Basic DVB-T2 LDPC code construction and validation.

use gf2_coding::ldpc::LdpcCode;
use gf2_coding::CodeRate;
use gf2_core::BitVec;

fn main() {
    println!("DVB-T2 LDPC Code Examples\n");
    println!("=========================\n");

    println!("Normal Frame Rate 1/2:");
    let code = LdpcCode::dvb_t2_normal(CodeRate::Rate1_2);
    println!("  Codeword length n: {}", code.n());
    println!("  Information bits k: {}", code.k());
    println!("  Parity bits m: {}", code.m());
    println!("  Code rate: {:.3}", code.rate());

    let zero_cw = BitVec::zeros(code.n());
    assert!(code.is_valid_codeword(&zero_cw));
    println!("  ✓ Zero codeword passes syndrome check\n");
}
