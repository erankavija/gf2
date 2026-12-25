# Standards conformance

`gf2-coding` implements the DVB-T2 forward error correction of ETSI EN 302 755
(`@/citation/Etsi2015`) and the 5G NR LDPC codes of 3GPP TS 38.212
(`@/citation/ThreeGpp2017`). This page states the supported configurations, the
codeword bit order and the external evidence each conformance test consumes.

## DVB-T2

### Configurations

| Component | Entry point | Supported configurations |
|---|---|---|
| BCH outer code | `bch::dvb_t2::dvb_t2_bch_code`, `DvbT2BchDecoder` | every `FrameSize` × `CodeRate`; parameters of EN 302 755 Tables 6a and 6b in [`params.rs`](../../crates/gf2-coding/src/bch/dvb_t2/params.rs) |
| LDPC inner code | `LdpcCode::dvb_t2_normal`, `LdpcCode::dvb_t2_short` | every `FrameSize` × `CodeRate`; `(N_ldpc, K_ldpc, Q_ldpc)` in `DvbParams::for_code`, parity address tables beside it in [`ldpc/dvb_t2/`](../../crates/gf2-coding/src/ldpc/dvb_t2/) |
| BCH + LDPC chain | `ldpc::dvb_t2::concat::DvbT2Concat`; `DvbT2ConcatBatchDecoder` beside it for batches of FECFRAMEs | every `FrameSize` × `CodeRate` |
| Bit interleaver (§6.1.3) | `ldpc::dvb_t2::bit_interleaver::DvbT2BitInterleaver` | QPSK, 16-QAM, 64-QAM, 256-QAM at rates 1/2, 2/3, 3/4 on both frame sizes and rate 3/5 on normal frames; QPSK is the identity, as §6.1.3 prescribes |
| Bit-to-cell-word demultiplexer (§6.2.1) and cell-word mapping (§6.2.2) | `ldpc::dvb_t2::cell_mapper::{DvbT2CellDemux, DvbT2CellMapper}` | QPSK, 16-QAM, 64-QAM, 256-QAM at every `FrameSize` × `CodeRate`; Tables 13(a) to 13(c) and 14(b) to 14(i), cells normalized per Table 15 |

The bit interleaver panics on other rates. Constellation rotation and the cell
interleaver are outside the library. The `gf2-sim` DVB-T2 stage chain
(`gf2_sim::stages::dvb_t2_bicm_stages`) composes the codec, the bit interleaver
and the cell mapper.

### Bit order

- **BCH.** EN 302 755 orders the message and the parity block from the
  highest-degree coefficient down. `dvb_t2_bch_code` therefore declares
  `DVB_T2_LAYOUT = SystematicLayout::MessageParityDescending`: coordinate `d`
  is a message bit for `d < K_bch` and a parity bit above it. The layout maps
  and the internal polynomial convention are defined in the `bch::encode`
  module rustdoc.
- **LDPC.** A FECFRAME is `[K_ldpc information bits | N_ldpc − K_ldpc parity
  bits]`, the BCH codeword occupying the information part.

### Test vectors

The external vectors are the DVB-T2 Verification and Validation reference
streams (`@/citation/DvbVerification2010`), distributed by the DVB Project at
<https://dvb.org/specifications/verification-validation/dvb-t2-reference-streams/>.
They are not redistributed in the repository. The tests read them from
`$DVB_TEST_VECTORS_PATH`, which holds
one unpacked `<stream>_CSP` archive per stream. The consumed test points are
TP04 (BBFRAME), TP05 (BCH codeword), TP06 (FECFRAME), TP07a (bit-interleaved
FECFRAME), TP07 (cell words) and TP08a (unrotated cells).

| Test target | Stream | Asserts |
|---|---|---|
| [`dvb_t2_bch_verification`](../../crates/gf2-coding/tests/dvb_t2_bch_verification.rs) | VV001-CR35 | `encode(TP04) = TP05`, singly and as a batch, and `decode(TP05) = TP04` through every error count from zero to `t` |
| [`dvb_t2_ldpc_verification`](../../crates/gf2-coding/tests/dvb_t2_ldpc_verification.rs) | VV001-CR35 | `encode(TP05) = TP06`, `H·c = 0` for TP06, and error-free `decode(TP06) = TP05` |
| [`dvb_t2_concat_batch_decoder`](../../crates/gf2-coding/tests/dvb_t2_concat_batch_decoder.rs) | VV001-CR35 | `encode(TP04) = TP06` through `DvbT2Concat`, and error-free `decode(TP06) = TP04` through `DvbT2Concat::decode_soft_counted` and through `DvbT2ConcatBatchDecoder` on each route |
| [`dvb_t2_chain_tp07a`](../../crates/gf2-coding/tests/dvb_t2_chain_tp07a.rs) | VV020-FEF, VV009-4KFFT, VV014-64QAM34 | `interleave(TP06) = TP07a` and `deinterleave(TP07a) = TP06` bit-exact (16-QAM 1/2, 64-QAM 2/3, 64-QAM 3/4, normal frame) |
| [`bch_oracle_agreement`](../../crates/gf2-coding/tests/bch_oracle_agreement.rs) | VV001-CR35 | the parity the BCH mother code gives a zero-padded TP04 BBFRAME equals that of TP05 |
| [`dvb_t2_cell_mapping_vv001`](../../crates/gf2-coding/tests/dvb_t2_cell_mapping_vv001.rs) | VV001-CR35 | on the first block: `interleave(TP06) = TP07a`, `demux(TP07a) = TP07`, `mux(TP07) = TP07a`, and the mapped cells of TP07a and of TP07 equal TP08a within the test's absolute per-component tolerance `CELL_TOL` (256-QAM 3/5, normal frame) |
| [`dvb_t2_chain_cells_vv001`](../../crates/gf2-sim/tests/dvb_t2_chain_cells_vv001.rs) (`gf2-sim`) | VV001-CR35 | the forward stages of `dvb_t2_bicm_stages` map the first TP04 BBFRAME to the TP08a cells within the test's absolute per-component tolerance `CELL_TOL` (256-QAM 3/5, normal frame) |

No test of this table checks the QPSK, 16-QAM or 64-QAM rows of the
demultiplexer or their cell mapping against a stream; unit tests of `cell_mapper` check the mapping of every order
against Tables 14(b) to 14(i).

Each test reads the first blocks of its streams. The VV001-CR35 tests run in
the fast tier. They print a skip notice and pass when `$DVB_TEST_VECTORS_PATH`
names no directory, and fail when the directory lacks the stream. The tests of
the other three streams are ignored, and fail when they run without their
stream. `dvb_t2_chain_tp07a` also compares the interleaver of every supported
configuration with the formulas and tables of §6.1.3 in the fast tier. The BCH
generator construction is checked against the standard's minimal polynomials
`g₁`…`g₁₂` by unit tests in `bch::dvb_t2`.

```bash
DVB_TEST_VECTORS_PATH=/path/to/streams \
  cargo nextest run -p gf2-coding -p gf2-sim --cargo-profile ci-test --profile ci \
  -E 'binary(/^dvb_t2_(bch|ldpc)_verification$/) | binary(dvb_t2_concat_batch_decoder) | binary(dvb_t2_chain_tp07a) | binary(bch_oracle_agreement) | binary(/^dvb_t2_(cell_mapping|chain_cells)_vv001$/)'
DVB_TEST_VECTORS_PATH=/path/to/streams \
  cargo nextest run -p gf2-coding --cargo-profile ci-test --profile ci \
  --run-ignored only -E 'binary(dvb_t2_chain_tp07a)'
```

## 5G NR LDPC

### Configurations

| Entry point | Supported configurations |
|---|---|
| `LdpcCode::nr_5g(base_graph, z)`, `QuasiCyclicLdpc::nr_5g(base_graph, z)` | BG1 and BG2 mother codes and their quasi-cyclic descriptions at every lifting size of TS 38.212 Table 5.3.2-1 (`nr_5g::all_lifting_sizes`) |
| `QuasiCyclicLdpc::nr_5g_rate_matched(base_graph, target_n, target_k)`, `Nr5gRateMatchedDecoder`, `Nr5gRateMatchedBatchDecoder` | shortened and punctured codes over either base graph; lifting size selected per §5.2.2 (`kb_for_z_selection`, `max_payload_for_lifting`) |
| `nr_5g::interleaver::{output_interleaver, interleave_bits, deinterleave_llrs}` | the §5.4.2.2 rate-matching bit interleaver for any `Q_m` dividing `E` |

The rate-matched code pads the message with zero filler bits to `K_b·Z`,
encodes with the mother code, and transmits the mother-code columns in
ascending order after removing the first `2Z` systematic columns, the filler
columns and the parity columns beyond `target_n`. The transmitted word is
therefore not `[message | parity]`; `Nr5gRateMatchedCode::extract_message`
recovers the message from a decoded mother codeword. Bit selection always
starts at column `2Z`; redundancy versions are not modelled.

### External evidence

[`data/ldpc/nr_5g/`](../../crates/gf2-coding/data/ldpc/nr_5g/) holds two kinds
of external data from `@/citation/Sionna2026`: the base-graph reference tables,
an independent published copy of TS 38.212 Tables 5.3.2-2 and 5.3.2-3, and
messages with the rate-matched codewords that Sionna's `LDPC5GEncoder` produces
for them, for configurations on both base graphs with punctured systematic
columns, truncated parity and filler bits. Their upstream version, licence,
digests, format and the encoder mode that corresponds to the rate matching
above are in
[`PROVENANCE.md`](../../crates/gf2-coding/data/ldpc/nr_5g/PROVENANCE.md), which
also records the evidence for the §5.4.2.2 interleaver.

| Test target | Asserts |
|---|---|
| [`nr5g_external_vectors`](../../crates/gf2-coding/tests/nr5g_external_vectors.rs) | the compiled-in shift table of every (base graph, `i_LS`) pair equals the reference; `nr_5g(bg, z)` equals the reference reduced `V mod Z` at every lifting size; substituting a wrong `i_LS` table is detected; for each Sionna vector configuration the rate-matched code selects Sionna's lifting size and filler count, its encoder reproduces the Sionna codewords bit for bit, and the Sionna codewords as noiseless LLRs decode to the Sionna messages through `Nr5gRateMatchedDecoder::decode_iterative` and through `Nr5gRateMatchedBatchDecoder` on each route, over a full wave and an incomplete final wave |
| unit tests in [`interleaver.rs`](../../crates/gf2-coding/src/ldpc/nr_5g/interleaver.rs) | permutations derived from the §5.4.2.2 loop |
| [`nr5g_regression`](../../crates/gf2-coding/tests/nr5g_regression.rs) | bit-exact codewords for fixed rate-matched `(n, k)` pairs; fixtures generated by the library itself, so they detect change, not conformance |

All three run in the fast tier with committed data; the fixture generator in
`nr5g_regression` is ignored.
