//! Convolutional codes: feedforward encoding and hard-decision Viterbi decoding.

use crate::error::CodeError;
use crate::traits::block::validate_length;
use crate::traits::{StreamingDecoder, StreamingEncoder};
use gf2_core::BitVec;

/// Largest number of shift-register stages: the register is a `u32` and its
/// mask `2^K - 1` is formed in it.
const MAX_CONSTRAINT_LENGTH: usize = u32::BITS as usize - 1;

/// A feedforward convolutional encoder.
#[derive(Debug, Clone)]
pub struct ConvolutionalEncoder {
    /// Constraint length (number of shift register stages)
    constraint_length: usize,
    /// Generator polynomials (one per output)
    generators: Vec<u32>,
    state: u32,
}

impl ConvolutionalEncoder {
    /// Creates a rate-1/n encoder with one generator mask per output; bit 0 of a
    /// mask taps the newest input bit.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::ConstraintLengthTooLong`] if `constraint_length`
    /// is greater than 31, the limit of [`ConvolutionalDecoder::new`].
    ///
    /// # Panics
    ///
    /// Panics if `constraint_length` is 0.
    pub fn new(constraint_length: usize, generators: Vec<u32>) -> Result<Self, CodeError> {
        assert!(constraint_length > 0, "constraint_length must be positive");
        if constraint_length > MAX_CONSTRAINT_LENGTH {
            return Err(CodeError::ConstraintLengthTooLong {
                constraint_length,
                limit: MAX_CONSTRAINT_LENGTH,
            });
        }
        Ok(Self {
            constraint_length,
            generators,
            state: 0,
        })
    }

    /// The shift register contents, newest input bit in bit 0.
    pub fn state(&self) -> u32 {
        self.state
    }

    /// Number of shift-register stages K, counting the newest input bit.
    pub fn constraint_length(&self) -> usize {
        self.constraint_length
    }

    /// Returns the code rate as (1, n) where n is the number of generators.
    pub fn rate(&self) -> (usize, usize) {
        (1, self.generators.len())
    }
}

impl StreamingEncoder for ConvolutionalEncoder {
    /// `input_len * n` for `n` generators.
    fn encoded_len(&self, input_len: usize) -> usize {
        input_len * self.generators.len()
    }

    /// Input bit `i` yields output bits `i * n..(i + 1) * n`, one per generator
    /// in order.
    fn encode_into(&mut self, input: &BitVec, output: &mut BitVec) -> Result<(), CodeError> {
        validate_length(self.encoded_len(input.len()), output.len())?;

        let mask = (1u32 << self.constraint_length) - 1;
        let (mut word, mut filled, mut offset) = (0u64, 0usize, 0usize);
        for i in 0..input.len() {
            self.state = ((self.state << 1) | u32::from(input.get(i))) & mask;
            for &gen in &self.generators {
                word |= u64::from((self.state & gen).count_ones() & 1) << filled;
                filled += 1;
                if filled == 64 {
                    output.write_bits(offset, &[word], 64);
                    (word, filled, offset) = (0, 0, offset + 64);
                }
            }
        }
        if filled > 0 {
            output.write_bits(offset, &[word], filled);
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.state = 0;
    }
}

/// Hard-decision Viterbi decoder with Hamming branch metrics. Traceback starts
/// from state 0, so the encoded stream must be terminated with K - 1 zero
/// bits. Each step tests every state pair: O(4^K * n) per input bit for `n`
/// generators.
#[derive(Clone)]
pub struct ConvolutionalDecoder {
    constraint_length: usize,
    generators: Vec<u32>,
    num_states: usize,
    metrics: Vec<u32>,
    prev_metrics: Vec<u32>,
    /// Survivor paths: `decisions[time * num_states + state] = (input_bit, prev_state)`
    decisions: Vec<(bool, usize)>,
}

impl std::fmt::Debug for ConvolutionalDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConvolutionalDecoder")
            .field("constraint_length", &self.constraint_length)
            .field("generators", &self.generators)
            .field("num_states", &self.num_states)
            .finish_non_exhaustive()
    }
}

impl ConvolutionalDecoder {
    /// `constraint_length` and `generators` must match the encoder's.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::ConstraintLengthTooLong`] if `constraint_length`
    /// is greater than 31.
    ///
    /// # Panics
    ///
    /// Panics if `constraint_length` is 0.
    pub fn new(constraint_length: usize, generators: Vec<u32>) -> Result<Self, CodeError> {
        assert!(constraint_length > 0, "constraint_length must be positive");
        if constraint_length > MAX_CONSTRAINT_LENGTH {
            return Err(CodeError::ConstraintLengthTooLong {
                constraint_length,
                limit: MAX_CONSTRAINT_LENGTH,
            });
        }

        let num_states = 1 << (constraint_length - 1);
        let mut metrics = vec![u32::MAX / 2; num_states];
        metrics[0] = 0;

        Ok(Self {
            constraint_length,
            generators,
            num_states,
            metrics,
            prev_metrics: vec![u32::MAX / 2; num_states],
            decisions: Vec::new(),
        })
    }

    /// Reserves survivor memory for `symbols` received symbols in total since
    /// the last reset. [`decode_into`](StreamingDecoder::decode_into) allocates
    /// nothing while the symbols received since the last reset stay within
    /// the reservation; [`reset`](StreamingDecoder::reset) keeps the memory.
    ///
    /// # Complexity
    ///
    /// Memory is `O(symbols / n * 2^(K-1))` survivor entries for `n`
    /// generators.
    pub fn reserve(&mut self, symbols: usize) {
        let entries = symbols / self.generators.len() * self.num_states;
        self.decisions
            .reserve(entries.saturating_sub(self.decisions.len()));
    }

    /// Hamming distance between the branch output of `full_state` and the
    /// `n` received symbols starting at `offset`.
    fn branch_metric(&self, full_state: usize, symbols: &BitVec, offset: usize) -> u32 {
        let masked_state = full_state & ((1 << self.constraint_length) - 1);
        self.generators
            .iter()
            .enumerate()
            .map(|(j, &gen)| {
                let expected = (masked_state & (gen as usize)).count_ones() & 1 == 1;
                u32::from(expected != symbols.get(offset + j))
            })
            .sum()
    }

    fn viterbi_step(&mut self, symbols: &BitVec, offset: usize) {
        std::mem::swap(&mut self.metrics, &mut self.prev_metrics);
        self.metrics.fill(u32::MAX / 2);

        let base = self.decisions.len();
        self.decisions.resize(base + self.num_states, (false, 0));

        for next_state in 0..self.num_states {
            let mut best_metric = u32::MAX / 2;
            let mut best_input = false;
            let mut best_prev = 0;

            for prev_state in 0..self.num_states {
                for input_bit in [false, true] {
                    let full_state = prev_state << 1 | (input_bit as usize);
                    let resulting_state = full_state & ((1 << (self.constraint_length - 1)) - 1);

                    if resulting_state != next_state {
                        continue;
                    }

                    let branch_metric = self.branch_metric(full_state, symbols, offset);
                    let path_metric = self.prev_metrics[prev_state].saturating_add(branch_metric);

                    if path_metric < best_metric {
                        best_metric = path_metric;
                        best_input = input_bit;
                        best_prev = prev_state;
                    }
                }
            }

            self.metrics[next_state] = best_metric;
            self.decisions[base + next_state] = (best_input, best_prev);
        }
    }

    fn steps(&self) -> usize {
        self.decisions.len() / self.num_states
    }

    /// Writes the survivor path ending in state 0 into `decoded`, which holds
    /// [`Self::steps`] bits.
    fn traceback_into(&self, decoded: &mut BitVec) {
        let mut state = 0usize; // End at state 0 (terminated)
        for t in (0..self.steps()).rev() {
            let (input_bit, prev_state) = self.decisions[t * self.num_states + state];
            decoded.set(t, input_bit);
            state = prev_state;
        }
    }
}

impl Default for ConvolutionalDecoder {
    fn default() -> Self {
        Self::new(3, vec![0b111, 0b101]).expect("a constraint length of 3 is supported")
    }
}

impl StreamingDecoder for ConvolutionalDecoder {
    /// Steps since the last reset plus `symbols_len / n` for `n` generators.
    fn decoded_len(&self, symbols_len: usize) -> usize {
        self.steps() + symbols_len / self.generators.len()
    }

    /// Writes the traceback over every symbol received since the last reset.
    /// Survivor memory grows past the [`reserve`](ConvolutionalDecoder::reserve)d
    /// capacity only.
    ///
    /// # Errors
    ///
    /// Returns [`CodeError::BufferLengthMismatch`] when `symbols.len()` is not
    /// a multiple of the number of generators, with the next multiple as
    /// `expected`, or when `decoded.len()` is not
    /// [`decoded_len(symbols.len())`](Self::decoded_len).
    fn decode_into(&mut self, symbols: &BitVec, decoded: &mut BitVec) -> Result<(), CodeError> {
        let n = self.generators.len();
        validate_length(symbols.len().next_multiple_of(n), symbols.len())?;
        validate_length(self.decoded_len(symbols.len()), decoded.len())?;

        for offset in (0..symbols.len()).step_by(n) {
            self.viterbi_step(symbols, offset);
        }
        self.traceback_into(decoded);
        Ok(())
    }

    fn reset(&mut self) {
        self.metrics.fill(u32::MAX / 2);
        self.metrics[0] = 0;
        self.prev_metrics.fill(u32::MAX / 2);
        self.decisions.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(values: &[bool]) -> BitVec {
        let mut v = BitVec::with_capacity(values.len());
        for &b in values {
            v.push_bit(b);
        }
        v
    }

    fn encode(encoder: &mut ConvolutionalEncoder, input: &BitVec) -> BitVec {
        let mut output = BitVec::zeros(encoder.encoded_len(input.len()));
        encoder.encode_into(input, &mut output).unwrap();
        output
    }

    fn decode(decoder: &mut ConvolutionalDecoder, symbols: &BitVec) -> BitVec {
        let mut decoded = BitVec::zeros(decoder.decoded_len(symbols.len()));
        decoder.decode_into(symbols, &mut decoded).unwrap();
        decoded
    }

    #[test]
    fn constraint_length_32_is_rejected() {
        let error = CodeError::ConstraintLengthTooLong {
            constraint_length: 32,
            limit: 31,
        };
        assert_eq!(
            ConvolutionalEncoder::new(32, vec![1]).err(),
            Some(error.clone())
        );
        assert_eq!(ConvolutionalDecoder::new(32, vec![1]).err(), Some(error));
    }

    #[test]
    #[should_panic(expected = "constraint_length")]
    fn encoder_rejects_zero_constraint_length() {
        ConvolutionalEncoder::new(0, vec![1]).unwrap();
    }

    #[test]
    fn encoder_accepts_constraint_length_31() {
        let mut encoder = ConvolutionalEncoder::new(31, vec![1, 0x4000_0001]).unwrap();
        assert_eq!(encode(&mut encoder, &bits(&[true])), bits(&[true, true]));
    }

    #[test]
    fn test_convolutional_encoder_creation() {
        let encoder = ConvolutionalEncoder::new(3, vec![0b111, 0b101]).unwrap();
        assert_eq!(encoder.constraint_length(), 3);
        assert_eq!(encoder.rate(), (1, 2));
    }

    #[test]
    fn test_convolutional_encoder_reset() {
        let mut encoder = ConvolutionalEncoder::new(3, vec![0b111, 0b101]).unwrap();
        encode(&mut encoder, &bits(&[true, true]));
        encoder.reset();

        assert_eq!(encode(&mut encoder, &bits(&[false])), bits(&[false, false]));
    }

    #[test]
    fn test_convolutional_encoder_basic() {
        let mut encoder = ConvolutionalEncoder::new(3, vec![0b111, 0b101]).unwrap();

        // With state = 001 (binary), gen1 = 111, gen2 = 101
        // output1 = 001 & 111 = 001 -> XOR = 1
        // output2 = 001 & 101 = 001 -> XOR = 1
        assert_eq!(encode(&mut encoder, &bits(&[true])), bits(&[true, true]));
    }

    #[test]
    fn test_convolutional_decoder_creation() {
        let decoder = ConvolutionalDecoder::new(3, vec![0b111, 0b101]).unwrap();
        assert_eq!(decoder.num_states, 4);
    }

    #[test]
    fn test_encode_decode_roundtrip() {
        let mut encoder = ConvolutionalEncoder::new(3, vec![0b111, 0b101]).unwrap();
        let mut decoder = ConvolutionalDecoder::new(3, vec![0b111, 0b101]).unwrap();

        // Terminate with K-1 zeros
        let message = bits(&[true, false, true, false, false]);
        let codeword = encode(&mut encoder, &message);

        assert_eq!(decode(&mut decoder, &codeword), message);
    }

    #[test]
    fn encoder_rejects_a_wrongly_sized_output_without_advancing() {
        let mut encoder = ConvolutionalEncoder::new(3, vec![0b111, 0b101]).unwrap();
        let mut output = BitVec::zeros(3);
        assert_eq!(
            encoder.encode_into(&bits(&[true]), &mut output),
            Err(CodeError::BufferLengthMismatch {
                expected: 2,
                actual: 3
            })
        );
        assert_eq!((encoder.state(), output), (0, BitVec::zeros(3)));
    }

    #[test]
    fn decoder_rejects_partial_steps_and_wrongly_sized_outputs() {
        let mut decoder = ConvolutionalDecoder::new(3, vec![0b111, 0b101]).unwrap();
        let mut decoded = BitVec::zeros(1);
        assert_eq!(
            decoder.decode_into(&BitVec::zeros(3), &mut decoded),
            Err(CodeError::BufferLengthMismatch {
                expected: 4,
                actual: 3
            })
        );
        assert_eq!(
            decoder.decode_into(&BitVec::zeros(4), &mut decoded),
            Err(CodeError::BufferLengthMismatch {
                expected: 2,
                actual: 1
            })
        );
        assert_eq!(decoder.decoded_len(0), 0);
    }

    /// One stream of the fixture the removed per-bit interface produced:
    /// `encoded` concatenates its outputs over `message_pattern(len)`, and
    /// `clean` and `noisy` are its traceback over `encoded` and over `encoded`
    /// with every symbol at a position congruent to 3 mod 11 flipped.
    struct PerBitFixture {
        constraint_length: usize,
        generators: [u32; 2],
        len: usize,
        encoded: &'static [u64],
        clean: &'static [u64],
        noisy: &'static [u64],
    }

    const PER_BIT_FIXTURES: &[PerBitFixture] = &[
        PerBitFixture {
            constraint_length: 3,
            generators: [0b111, 0b101],
            len: 0,
            encoded: &[],
            clean: &[],
            noisy: &[],
        },
        PerBitFixture {
            constraint_length: 3,
            generators: [0b111, 0b101],
            len: 1,
            encoded: &[0x0000000000000003],
            clean: &[0x0000000000000000],
            noisy: &[0x0000000000000000],
        },
        PerBitFixture {
            constraint_length: 3,
            generators: [0b111, 0b101],
            len: 63,
            encoded: &[0xb03acd2895b3449b, 0x3a261fa28737d262],
            clean: &[0x1ba6d12ec18b7c57],
            noisy: &[0x1ba6d12ec18b7c57],
        },
        PerBitFixture {
            constraint_length: 3,
            generators: [0b111, 0b101],
            len: 64,
            encoded: &[0x11f4acdf703987eb, 0x898a255be626f496],
            clean: &[0x1dbf3b97a96241d3],
            noisy: &[0x1dbf3b97a96241d3],
        },
        PerBitFixture {
            constraint_length: 3,
            generators: [0b111, 0b101],
            len: 65,
            encoded: &[0xfafa11c37e55849b, 0x587eb3496c396f4a, 0x0000000000000001],
            clean: &[0x74c5e1e599a84fd7, 0x0000000000000000],
            noisy: &[0x34c5e1e599a84fd7, 0x0000000000000000],
        },
        PerBitFixture {
            constraint_length: 7,
            generators: [0o171, 0o133],
            len: 0,
            encoded: &[],
            clean: &[],
            noisy: &[],
        },
        PerBitFixture {
            constraint_length: 7,
            generators: [0o171, 0o133],
            len: 1,
            encoded: &[0x0000000000000003],
            clean: &[0x0000000000000000],
            noisy: &[0x0000000000000000],
        },
        PerBitFixture {
            constraint_length: 7,
            generators: [0o171, 0o133],
            len: 63,
            encoded: &[0x4a34d9bdda38ef57, 0x1c0941258c1a73d2],
            clean: &[0x00a6d12ec18b7c57],
            noisy: &[0x00a6d12ec18b7c57],
        },
        PerBitFixture {
            constraint_length: 7,
            generators: [0o171, 0o133],
            len: 64,
            encoded: &[0x2aa84050897253e7, 0x0faf4172f0e19277],
            clean: &[0x009f3b97a96241d3],
            noisy: &[0x013f3b97a96241d3],
        },
        PerBitFixture {
            constraint_length: 7,
            generators: [0o171, 0o133],
            len: 65,
            encoded: &[0xc32b1db2d82d2f57, 0xe53d352a65991ab3, 0x0000000000000002],
            clean: &[0x04c5e1e599a84fd7, 0x0000000000000000],
            noisy: &[0x038de1e599a84fd7, 0x0000000000000000],
        },
    ];

    fn message_pattern(len: usize) -> BitVec {
        let mut x = (len as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut message = BitVec::with_capacity(len);
        for _ in 0..len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            message.push_bit(x & 1 == 1);
        }
        message
    }

    fn noisy(encoded: &BitVec) -> BitVec {
        let mut corrupted = encoded.clone();
        for p in (3..encoded.len()).step_by(11) {
            corrupted.set(p, !encoded.get(p));
        }
        corrupted
    }

    #[test]
    fn streaming_traits_reproduce_the_per_bit_fixture_across_chunk_splits() {
        for case in PER_BIT_FIXTURES {
            let message = message_pattern(case.len);
            let n = case.generators.len();
            let encoded = BitVec::from_words(case.encoded.to_vec(), case.len * n);
            let label = format!("K={} len={}", case.constraint_length, case.len);
            for split in [0, case.len / 2, case.len] {
                let mut encoder =
                    ConvolutionalEncoder::new(case.constraint_length, case.generators.to_vec())
                        .unwrap();
                let mut decoder =
                    ConvolutionalDecoder::new(case.constraint_length, case.generators.to_vec())
                        .unwrap();
                let mut streamed = encode(
                    &mut encoder,
                    &BitVec::from_bitslice(message.bit_slice(..split)),
                );
                let tail = encode(
                    &mut encoder,
                    &BitVec::from_bitslice(message.bit_slice(split..)),
                );
                for i in 0..tail.len() {
                    streamed.push_bit(tail.get(i));
                }
                assert_eq!(streamed, encoded, "{label} encode split at {split}");

                for (symbols, words) in [(&encoded, case.clean), (&noisy(&encoded), case.noisy)] {
                    decoder.reset();
                    let head = symbols.bit_slice(..split * n);
                    decode(&mut decoder, &BitVec::from_bitslice(head));
                    let decoded = decode(
                        &mut decoder,
                        &BitVec::from_bitslice(symbols.bit_slice(split * n..)),
                    );
                    let expected = BitVec::from_words(words.to_vec(), case.len);
                    assert_eq!(decoded, expected, "{label} decode split at {split}");
                }
            }
        }
    }
}
