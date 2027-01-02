#!/usr/bin/env python3
"""Prepare Sionna 2.0.1 reference data in GF2_NR5G_REFERENCE_DIR.

See PROVENANCE.md for the pinned environment and file formats.
"""

import argparse
import hashlib
import os
from importlib.metadata import distribution
from pathlib import Path

# (base graph, n, k): the rate-matched tuples of `tests/nr5g_external_vectors.rs`.
CONFIGURATIONS = [
    (1, 1584, 528),
    (1, 880, 440),
    (1, 924, 616),
    (1, 792, 660),
    (2, 600, 200),
    (2, 704, 352),
    (2, 540, 360),
]

# One full wave of the batch decoder and a final wave of one frame.
FRAMES = 9


def message_bits(bg, n, k, frame):
    """The first `k` bits of a SHA-256 counter stream keyed by the tuple and
    frame, each digest read most significant bit first."""
    bits = []
    counter = 0
    while len(bits) < k:
        seed = f"gf2/nr5g/sionna-vectors/bg{bg}/n{n}/k{k}/frame{frame}/{counter}"
        for byte in hashlib.sha256(seed.encode("ascii")).digest():
            bits.extend((byte >> shift) & 1 for shift in range(7, -1, -1))
        counter += 1
    return bits[:k]


def to_hex(bits):
    """Hex digit `j` holds bits `4j..4j+3`, the lowest index in the most
    significant position; the final digit is zero-padded."""
    padded = bits + [0] * (-len(bits) % 4)
    return "".join(
        f"{padded[i] << 3 | padded[i + 1] << 2 | padded[i + 2] << 1 | padded[i + 3]:x}"
        for i in range(0, len(padded), 4)
    )


def render():
    import torch
    from sionna.phy.fec.ldpc.encoding import LDPC5GEncoder

    lines = [
        "# 5G NR LDPC messages and rate-matched codewords of Sionna's LDPC5GEncoder.",
        "# Format and provenance: crates/gf2-coding/data/ldpc/nr_5g/PROVENANCE.md in gf2.",
        "# sionna-no-rt 2.0.1",
    ]
    for bg, n, k in CONFIGURATIONS:
        # No output interleaver (`num_bits_per_symbol=None`) and no redundancy
        # version: the codeword is the start of the circular buffer.
        encoder = LDPC5GEncoder(k, n, num_bits_per_symbol=None, bg=f"bg{bg}", device="cpu")
        lines.append(
            f"config bg={bg} n={n} k={k} z={encoder.z} k_filler={encoder.k_filler}"
        )
        messages = [message_bits(bg, n, k, frame) for frame in range(FRAMES)]
        codewords = encoder(torch.tensor(messages, dtype=torch.float32))
        for message, codeword in zip(messages, codewords.to(torch.int64).tolist()):
            assert len(codeword) == n and set(codeword) <= {0, 1}
            lines.append(f"frame {to_hex(message)} {to_hex(codeword)}")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="compare instead of writing")
    args = parser.parse_args()
    directory = os.environ.get("GF2_NR5G_REFERENCE_DIR")
    if not directory:
        parser.error("set GF2_NR5G_REFERENCE_DIR to a directory outside the repository")
    output = Path(directory).resolve()
    root = next((p for p in Path(__file__).resolve().parents if (p / ".git").exists()), None)
    if root is not None and output.is_relative_to(root):
        parser.error("choose a directory outside the repository")
    package = distribution("sionna-no-rt")
    if package.version != "2.0.1":
        parser.error("expected sionna-no-rt 2.0.1")
    files = {
        name: package.locate_file(f"sionna/phy/fec/ldpc/codes/{name}").read_bytes()
        for name in ("5G_bg1.csv", "5G_bg2.csv")
    }
    files["sionna_ldpc5g_vectors.txt"] = render().encode("ascii")
    if not args.check:
        output.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        path = output / name
        if args.check:
            if path.read_bytes() != data:
                raise SystemExit(f"{path} differs from Sionna 2.0.1")
        else:
            path.write_bytes(data)


if __name__ == "__main__":
    main()
