//! Rate-1/2, K=3 convolutional code with generators (7, 5) octal and free distance 5: terminated
//! encoding and hard-decision Viterbi decoding. A short-constraint-length analogue of the K=7 code
//! of `@/citation/Ccsds2017`.

use gf2_coding::traits::{StreamingDecoder, StreamingEncoder};
use gf2_coding::{ConvolutionalDecoder, ConvolutionalEncoder};
use gf2_core::BitVec;

fn main() {
    let mut encoder = ConvolutionalEncoder::new(3, vec![0b111, 0b101]).unwrap();
    let mut decoder = ConvolutionalDecoder::new(3, vec![0b111, 0b101]).unwrap();

    let message = [true, false, true, true];

    let codeword = encode_with_trace(&mut encoder, &message);

    let _decoded_clean = decode_message(&mut decoder, &codeword, &message);

    test_error_correction(&mut decoder, &codeword, &message);

    print_performance_summary();
}

/// Encodes one bit per call to trace the register; a whole stream is a single
/// `encode_into` call.
fn encode_with_trace(encoder: &mut ConvolutionalEncoder, message: &[bool]) -> Vec<bool> {
    encoder.reset();
    let mut codeword = Vec::new();
    let mut input = BitVec::zeros(1);
    let mut output = BitVec::zeros(encoder.encoded_len(1));

    print_encoder_header(encoder);
    print_message_info(message);
    print_encoding_table_header();

    // Termination: K-1 zero bits return the encoder to state 0.
    let termination = encoder.constraint_length() - 1;
    let stream = message
        .iter()
        .copied()
        .chain(std::iter::repeat_n(false, termination));
    for (t, bit) in stream.enumerate() {
        if t == message.len() {
            print_encoding_separator();
        }
        let old_state = encoder.state();
        input.set(0, bit);
        encoder
            .encode_into(&input, &mut output)
            .expect("output holds encoded_len(1) bits");
        let new_state = encoder.state();
        let symbols: Vec<bool> = (0..output.len()).map(|i| output.get(i)).collect();
        codeword.extend_from_slice(&symbols);

        print_encoding_step(t + 1, bit, old_state, new_state, &symbols);
    }

    print_encoding_table_footer();
    print_codeword_info(&codeword, message.len());

    codeword
}

fn decode(decoder: &mut ConvolutionalDecoder, received: &[bool]) -> Vec<bool> {
    let mut symbols = BitVec::with_capacity(received.len());
    for &bit in received {
        symbols.push_bit(bit);
    }
    decoder.reset();
    let mut decoded = BitVec::zeros(decoder.decoded_len(symbols.len()));
    decoder
        .decode_into(&symbols, &mut decoded)
        .expect("whole symbol pairs and a decoded_len-bit output");
    (0..decoded.len()).map(|i| decoded.get(i)).collect()
}

fn decode_message(
    decoder: &mut ConvolutionalDecoder,
    codeword: &[bool],
    message: &[bool],
) -> Vec<bool> {
    let decoded = decode(decoder, codeword);

    print_decoding_result(
        "without errors",
        codeword,
        &decoded[..message.len()],
        message,
    );

    decoded
}

fn test_error_correction(decoder: &mut ConvolutionalDecoder, codeword: &[bool], message: &[bool]) {
    for num_errors in 1..=3 {
        let error_positions: Vec<usize> = match num_errors {
            1 => vec![1],
            2 => vec![1, 5],
            _ => vec![1, 5, 9],
        };

        let corrupted = introduce_errors(codeword, &error_positions);
        let decoded = decode(decoder, &corrupted);

        print_error_correction_result(
            &corrupted,
            &decoded[..message.len()],
            message,
            num_errors,
            &error_positions,
        );
    }
}

fn introduce_errors(codeword: &[bool], positions: &[usize]) -> Vec<bool> {
    let mut corrupted = codeword.to_vec();
    for &pos in positions {
        if pos < corrupted.len() {
            corrupted[pos] = !corrupted[pos];
        }
    }
    corrupted
}

fn bits_to_string(bits: &[bool]) -> String {
    bits.iter().map(|&b| if b { '1' } else { '0' }).collect()
}

fn print_encoder_header(encoder: &ConvolutionalEncoder) {
    println!("=== NASA Rate-1/2, K=3 Convolutional Code Example ===\n");
    println!("Encoder parameters:");
    println!("  Constraint length K = {}", encoder.constraint_length());
    println!("  Code rate = 1/{}", encoder.rate().1);
    println!("  Generator polynomials:");
    println!("    G_1 = 111_2 = 7_8 (octal)");
    println!("    G_2 = 101_2 = 5_8 (octal)");
    println!();
}

fn print_message_info(message: &[bool]) {
    println!("Message to encode: {:?}", bits_to_string(message));
    println!("Message length: {} bits", message.len());
    println!();
}

fn print_encoding_table_header() {
    println!("Encoding trace:");
    println!("┌──────┬───────┬──────────┬──────────────┬────────┐");
    println!("│ Time │ Input │  State   │   Register   │ Output │");
    println!("├──────┼───────┼──────────┼──────────────┼────────┤");
}

fn print_encoding_step(time: usize, input: bool, old_state: u32, new_state: u32, output: &[bool]) {
    println!(
        "│  {:2}  │   {}   │ {:02b} → {:02b} │ {:03b} ({:3}) │   {}{}   │",
        time,
        if input { '1' } else { '0' },
        old_state >> 1,
        new_state >> 1,
        new_state,
        new_state,
        if output[0] { '1' } else { '0' },
        if output[1] { '1' } else { '0' },
    );
}

fn print_encoding_separator() {
    println!("├──────┼───────┼──────────┼──────────────┼────────┤");
}

fn print_encoding_table_footer() {
    println!("└──────┴───────┴──────────┴──────────────┴────────┘");
    println!();
}

fn print_codeword_info(codeword: &[bool], message_len: usize) {
    println!("Encoded codeword: {}", bits_to_string(codeword));
    println!(
        "Codeword length: {} bits (rate = {}/{})",
        codeword.len(),
        message_len,
        codeword.len(),
    );
    println!();
}

fn print_decoding_result(description: &str, received: &[bool], decoded: &[bool], message: &[bool]) {
    println!("Decoding {}:", description);
    println!("  Received: {}", bits_to_string(received));
    println!(
        "  Decoded:  {} (first {} bits)",
        bits_to_string(decoded),
        message.len()
    );
    println!(
        "  Match: {}",
        if decoded == message {
            "✓ Correct!"
        } else {
            "✗ Error"
        }
    );
    println!();
}

fn print_error_correction_result(
    corrupted: &[bool],
    decoded: &[bool],
    message: &[bool],
    num_errors: usize,
    error_positions: &[usize],
) {
    let num_correct = decoded.iter().zip(message).filter(|(a, b)| a == b).count();

    println!(
        "Decoding with {} error(s) at position(s) {:?}:",
        num_errors, error_positions
    );
    println!("  Received: {}", bits_to_string(corrupted));
    println!(
        "  Decoded:  {} (first {} bits)",
        bits_to_string(decoded),
        message.len()
    );
    println!(
        "  Correct bits: {}/{} ({:.1}%)",
        num_correct,
        message.len(),
        100.0 * num_correct as f64 / message.len() as f64,
    );
    println!(
        "  Status: {}",
        if num_correct == message.len() {
            "✓ All errors corrected!"
        } else {
            "⚠ Some errors remain"
        }
    );
    println!();
}

fn print_performance_summary() {
    println!("=== Performance Characteristics ===\n");
    println!("Free distance d_free ≈ 5 for K=3, rate-1/2");
    println!("Guaranteed error correction: t = floor((d_free-1)/2) = 2 errors");
    println!("Error detection: up to d_free - 1 = 4 errors");
    println!();
    println!("For comparison with industry standards:");
    println!("  - NASA K=3: d_free ≈ 5  (educational)");
    println!("  - GSM K=5:  d_free ≈ 7  (mobile phones)");
    println!("  - NASA K=7: d_free = 10 (deep space, GPS)");
    println!();
    println!("=== Further Reading ===\n");
    println!("• Viterbi, A. J. (1967). \"Error bounds for convolutional codes\"");
    println!("• Lin, S., & Costello, D. J. (2004). \"Error Control Coding\" (Chapter 11-12)");
    println!("• NASA/CCSDS TM Synchronization and Channel Coding (CCSDS 131.0-B-3)");
}
