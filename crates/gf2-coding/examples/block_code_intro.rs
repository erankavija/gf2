//! Parameters, systematic encoding, parity-check validation and syndrome-based
//! error detection on the Hamming(7,4) code.

use gf2_coding::traits::block::{BlockEncoder, GeneratorMatrixAccess};
use gf2_coding::LinearBlockCode;
use gf2_core::BitVec;

fn main() {
    println!("=== Understanding Block Codes ===\n");

    let code = LinearBlockCode::hamming(3);

    println!("📊 Code Parameters:");
    println!(
        "   n = {} (codeword length - what gets transmitted)",
        code.n()
    );
    println!("   k = {} (message length - your actual data)", code.k());
    let rate = code.rate();
    println!(
        "   Rate = {:.2} ({}/{} = fraction of useful data)",
        rate,
        code.k(),
        code.n()
    );

    let g = code.generator_matrix().unwrap();
    println!("   Generator matrix: {} × {} matrix", g.rows(), g.cols());

    println!("\n🔧 Systematic Encoding:");
    // Message coordinate i is the generator column equal to the unit vector e_i.
    let message_coordinates: Vec<usize> = (0..code.k())
        .map(|i| {
            (0..code.n())
                .find(|&c| (0..code.k()).all(|r| g.get(r, c) == (r == i)))
                .expect("a systematic generator has an identity column per message bit")
        })
        .collect();
    let parity_coordinates: Vec<usize> = (0..code.n())
        .filter(|c| !message_coordinates.contains(c))
        .collect();
    println!("   Message coordinates: {message_coordinates:?} (your data, unchanged)");
    println!("   Parity coordinates:  {parity_coordinates:?} (computed parity checks)");
    println!(
        "   Canonical [message | parity] order: {}",
        gf2_coding::traits::block::GeneratorMatrixAccess::has_canonical_message_order(&code)
            .unwrap()
    );

    let mut message = BitVec::zeros(4);
    message.set(0, true);

    let codeword = code.encode(&message).unwrap();
    let projected = code.project_message(&codeword);
    assert_eq!(projected, message, "project_message recovers the message");
    println!("\n   Example with message [1 0 0 0]:");
    print!("   Message:  [");
    for i in 0..code.k() {
        print!("{}", if projected.get(i) { "1" } else { "0" });
        if i < code.k() - 1 {
            print!(" ");
        }
    }
    println!("] (project_message of the codeword)");

    print!("   Parity:   [");
    for (i, &c) in parity_coordinates.iter().enumerate() {
        print!("{}", if codeword.get(c) { "1" } else { "0" });
        if i + 1 < parity_coordinates.len() {
            print!(" ");
        }
    }
    println!("] (added redundancy)");

    println!("\n✅ Parity Check Validation:");
    println!("   Valid codewords satisfy: H × c = 0 (over GF(2))");
    println!("   where H is the parity-check matrix");

    let syndrome = code.syndrome(&codeword).unwrap_or_else(|| BitVec::zeros(0));

    if syndrome.count_ones() == 0 {
        println!("   ✓ Syndrome is zero → valid codeword");
    } else {
        println!("   ✗ Non-zero syndrome → errors detected");
    }

    println!("\n🔍 Error Detection:");
    let mut corrupted = codeword.clone();
    corrupted.set(0, !corrupted.get(0));

    print!("   Original:  [");
    for i in 0..codeword.len() {
        print!("{}", if codeword.get(i) { "1" } else { "0" });
    }
    println!("]");
    print!("   Corrupted: [");
    for i in 0..corrupted.len() {
        print!("{}", if corrupted.get(i) { "1" } else { "0" });
    }
    println!("] (flipped bit 0)");

    let syndrome2 = code.syndrome(&corrupted).unwrap();
    print!("   Syndrome:  [");
    for i in 0..syndrome2.len() {
        print!("{}", if syndrome2.get(i) { "1" } else { "0" });
    }
    println!("]");

    if syndrome2.count_ones() > 0 {
        println!("   ✓ Non-zero syndrome → error detected!");
    }

    println!("\n📦 Block Processing:");
    println!("   Block codes process data in fixed-size chunks");
    println!("   For long messages, split into {}-bit blocks", code.k());

    let messages = [
        {
            let mut bv = BitVec::from_bytes_le(&[0b0000]);
            bv.resize(4, false);
            bv
        },
        {
            let mut bv = BitVec::from_bytes_le(&[0b1111]);
            bv.resize(4, false);
            bv
        },
        {
            let mut bv = BitVec::from_bytes_le(&[0b1010]);
            bv.resize(4, false);
            bv
        },
    ];

    println!("\n   Example: Encoding 3 blocks (12 bits total)");
    for (i, msg) in messages.iter().enumerate() {
        let cw = code.encode(msg).unwrap();
        print!("   Block {}: [", i + 1);
        for j in 0..msg.len() {
            print!("{}", if msg.get(j) { "1" } else { "0" });
        }
        print!("] → [");
        for j in 0..cw.len() {
            print!("{}", if cw.get(j) { "1" } else { "0" });
        }
        println!("]");
    }

    println!("\n💡 Key Concepts:");
    println!("   • Block codes operate on fixed-size chunks");
    println!("   • Rate k/n determines bandwidth efficiency");
    println!("   • Systematic encoding preserves message bits");
    println!("   • Syndrome checks detect (and help correct) errors");
    println!("   • Higher redundancy (lower rate) → better correction");
}
