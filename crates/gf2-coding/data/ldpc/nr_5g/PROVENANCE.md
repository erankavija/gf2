# 5G NR LDPC external reference data — provenance

The fast tests in `crates/gf2-coding/tests/nr5g_external_vectors.rs` compare
each base graph with a SHA-256 digest computed from Sionna's reference
tables. For each graph, serialize the dense shift matrices in lifting-set
order, row by row, as signed little-endian 16-bit integers. Absent edges
have value $-1$. The tests also check lifting at every supported size and
exercise rate-matched encoding and decoding on both graphs.

## Direct comparison with Sionna

With the [pinned environment](#generation) active, run from the repository root.
The script copies the base-graph CSVs from the installed wheel and generates
message and codeword pairs in an external directory. Set
`GF2_NR5G_REFERENCE_DIR` to that directory for subsequent runs.
The generator's `--check` option compares all three files without writing them.

```bash
export GF2_NR5G_REFERENCE_DIR="$(mktemp -d)"
python -B crates/gf2-coding/data/ldpc/nr_5g/generate_sionna_vectors.py
cargo nextest run -p gf2-coding --cargo-profile ci-test --profile ci \
  --test nr5g_external_vectors --run-ignored only -E 'test(host_data::)'
```

## Files

| File | Contents | Edges | SHA-256 |
|------|----------|-------|---------|
| `5G_bg1.csv` | TS 38.212 Table 5.3.2-2 (BG1, 46x68), all 8 per-`i_LS` shift columns | 316 | `4ae766634def05dc45e4903c775a5ad7e1feb067747a644504b6d8c90d33b1ed` |
| `5G_bg2.csv` | TS 38.212 Table 5.3.2-3 (BG2, 42x52), all 8 per-`i_LS` shift columns | 197 | `4f4db6f7607446984c0b1dc6243bff4286f6fbad3a477f29d84a5e0edab523fb` |

## Upstream source

- Project: NVIDIA Sionna (`@/citation/Sionna2026`; an independent, published
  5G NR implementation)
- Repository: <https://github.com/NVlabs/sionna>
- Upstream paths:
  - `src/sionna/phy/fec/ldpc/codes/5G_bg1.csv` (blob `ad2472a1b9954ffec152fff834e8edda667660a2`)
  - `src/sionna/phy/fec/ldpc/codes/5G_bg2.csv` (blob `f8dc34c19acd540ba941b12285fa5b4acdc68d24`)
- Release: [v2.0.1](https://github.com/NVlabs/sionna/tree/v2.0.1), commit
  `04ddb9312116b408093b9d3ad363a3df355093a6`.
- The [Sionna license](https://github.com/NVlabs/sionna/blob/v2.0.1/LICENSE)
  identifies the upstream files as Apache-2.0, copyright (c) 2021-2026
  NVIDIA CORPORATION & AFFILIATES.

## Format

The semicolon-delimited CSVs have two header lines and one line per edge.

- Column 1: base-graph row index. Blank means "same row as the previous
  line" (run-length encoding of the row index).
- Column 2: base-graph column index.
- Columns 3..10: the shift value `V` for lifting set `i_LS` = 0..7
  (TS 38.212 Table 5.3.2-1 defines the sets). Entries absent from the file
  are `-1` (no connection / zero circulant block).

The actual circulant shift applied for a lifting size `Z` is `V mod Z`.

## Encoder message and codeword vectors

| File | Contents | SHA-256 |
|------|----------|---------|
| `sionna_ldpc5g_vectors.txt` | messages and the rate-matched codewords of Sionna's `LDPC5GEncoder`, per rate-matched configuration | `1212a028a6636644637e174fbc51491ac2c5bc1119cbcf15ab732a4d5f06864d` |
| `generate_sionna_vectors.py` | the generator; gf2 code under the repository licence | — |

### Upstream source

- Project: NVIDIA Sionna (`@/citation/Sionna2026`), class
  `sionna.phy.fec.ldpc.encoding.LDPC5GEncoder`.
- Repository: <https://github.com/NVlabs/sionna>, tag `v2.0.1`, commit
  `04ddb9312116b408093b9d3ad363a3df355093a6`.
- Distribution executed: PyPI wheel `sionna_no_rt-2.0.1-py3-none-any.whl`
  (SHA-256 `62e919c8db9e6c046ba2abb96345bbb3ff0385318c4a54d5b1a413a6b8da8b01`),
  the same release without the ray-tracing dependency.
- The gf2 generator records the input messages and the unmodified encoder's
  output as hexadecimal text.

### Generation

The reference environment uses CPython 3.12.12 with

```
sionna-no-rt==2.0.1
torch==2.9.1+cpu        # https://download.pytorch.org/whl/cpu
numpy==2.5.3
scipy==1.18.1
h5py==3.16.0
matplotlib==3.11.2
importlib-resources==7.1.0
```

The messages are the leading bits of a SHA-256 counter stream keyed by the
configuration and frame index (`message_bits` in the generator), so they do
not depend on a random-number library.

### Correspondence to `Nr5gRateMatchedCode`

The encoder is constructed as `LDPC5GEncoder(k, n, num_bits_per_symbol=None,
bg=...)` and called without `rv`. In that mode it appends zero filler bits to
`K_b·Z`, encodes with the mother code, removes the filler columns and the
first `2Z` systematic columns, and returns the first `n` remaining bits in
ascending column order, with no output interleaver and no redundancy-version
offset. That is the transmitted word of
`QuasiCyclicLdpc::nr_5g_rate_matched(bg, n, k)`. The base graph is an explicit
argument on both sides; the lifting size is selected by each implementation
and compared by the test.

### Format

ASCII text. Lines starting with `#` are comments; the third names the Sionna
distribution version observed at generation.

```
config bg=<1|2> n=<n> k=<k> z=<Z> k_filler=<K_b·Z − k>
frame <message> <codeword>
```

A `config` line opens a configuration with the lifting size and filler count
Sionna reports; the `frame` lines up to the next `config` line belong to it.
`<message>` holds `k` bits and `<codeword>` `n` bits as lowercase hexadecimal:
digit `j` holds bits `4j..4j+3` with the lowest index in the most significant
position, and the final digit is zero-padded. Each configuration holds enough
frames for one full wave of the batch decoder and an incomplete final wave.

## §5.4.2.2 bit-interleaver external validation

The TS 38.212 clause 5.4.2.2 rate-matching bit interleaver implemented in
`crates/gf2-coding/src/ldpc/nr_5g/interleaver.rs` (`output_interleaver`) was
validated against:

1. The spec text of clause 5.4.2.2 (TS 38.212 V16.4.0, 2020-12), which defines
   the mapping verbatim as

   ```text
   for j = 0 to E/Qm - 1
       for i = 0 to Qm - 1
           f_{i + j*Qm} = e_{i*(E/Qm) + j}
   ```

2. NVIDIA Sionna's `LDPC5GEncoder.generate_out_int`
   (`src/sionna/phy/fec/ldpc/encoding.py`, tag `v2.0.1`; Apache-2.0, the same project as the BG1/BG2 tables above), which
   builds the identical gather permutation
   `perm_seq[i + j*num_bits_per_symbol] = i*(n/num_bits_per_symbol) + j` and the
   inverse via `np.argsort(perm_seq)`.

   <https://github.com/NVlabs/sionna/blob/v2.0.1/src/sionna/phy/fec/ldpc/encoding.py>

The worked-example unit tests in `interleaver.rs`
(`test_worked_example_qm2_e6` → `perm = [0,3,1,4,2,5]`, plus `Q_m ∈ {4,6}`
cases) are derived directly from the spec loop and reproduce
`generate_out_int(E, Q_m)` for those parameters.
