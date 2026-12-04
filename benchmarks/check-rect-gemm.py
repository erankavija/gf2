#!/usr/bin/env python3
"""Check paired Rust and reference rectangular GEMM cells without timing them."""

import argparse
from enum import Enum
import os
from pathlib import Path
from runpy import run_path
import subprocess


def run(binary, mode, *args):
    env = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1")
    return subprocess.check_output(
        [binary, mode, *map(str, args)], env=env, text=True, timeout=30
    ).splitlines()


def integers(text, separator=None):
    return tuple(map(int, text.split(separator)))


_prime_config = run_path(str(Path(__file__).with_name("reference") / "comparison_primes.py"))
ComparisonScope = _prime_config["ComparisonScope"]
load_primes = _prime_config["load"]
PRIMES = load_primes()
SHARED_PRIMES = tuple(field.modulus for field in PRIMES if field.scope is ComparisonScope.SHARED)
M4RIE_FIELDS = (0x7, 0xB, 0x13, 0x25, 0x43, 0x83, 0x11D, 0x1002D)
BINARY_FIELDS = (2, *M4RIE_FIELDS, 0x100008299)


class FieldFamily(Enum):
    PRIME = "--rect"
    BINARY = "--rect-binary"


def binary_product(a, b, polynomial):
    product = 0
    leading = 1 << (polynomial.bit_length() - 1)
    while b:
        if b & 1:
            product ^= a
        b >>= 1
        a <<= 1
        if a & leading:
            a ^= polynomial
    return product


def scalar_product(a, b, field, m, k, n, binary):
    product = []
    for i in range(m):
        for j in range(n):
            value = 0
            for t in range(k):
                left, right = a[i * k + t], b[t * n + j]
                if binary:
                    value ^= binary_product(left, right, field)
                else:
                    value = (value + left * right) % field
            product.append(value)
    return tuple(product)


def paired_shapes(fields):
    return {(field, 1024, 1024, n) for field in fields for n in (8, 32)}


def grid(rust, family, invoke=run, *, fields=None, paired=None):
    listed = [integers(line, ",") for line in invoke(rust, family.value + "-list")]
    if fields is None:
        fields = BINARY_FIELDS if family is FieldFamily.BINARY else (p.modulus for p in PRIMES)
    expected = paired_shapes(fields)
    if (len(listed) != len(expected) or any(len(cell) != 6 for cell in listed)
            or {cell[:4] for cell in listed} != expected
            or (paired is not None and set(listed) != paired)):
        raise ValueError(f"unexpected paired grid: {listed}")
    return listed


def fixtures(rust, family, listed, invoke=run):
    binary = family is FieldFamily.BINARY
    for full, fixture in zip(listed, invoke(rust, family.value + "-smoke"), strict=True):
        descriptor = fixture.split(",")
        case = tuple(map(int, descriptor[:6]))
        field, m, k, n, _, _ = case
        if case != (full[0], 5, 65, full[3] // 4, *full[4:]):
            raise ValueError(f"fixture dimensions or seeds drifted: {case}")

        a, b, c = map(integers, descriptor[6:])
        if (len(a), len(b), len(c)) != (m * k, k * n, m * n):
            raise ValueError(f"wrong fixture lengths: {case}")
        if c != scalar_product(a, b, field, m, k, n, binary):
            raise ValueError(f"product differs from independent scalar multiplication: {case}")
        yield full, (case, (a, b, c))


def splitmix(seed):
    mask = (1 << 64) - 1
    while True:
        seed = (seed + 0x9E3779B97F4A7C15) & mask
        z = ((seed ^ (seed >> 30)) * 0xBF58476D1CE4E5B9) & mask
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & mask
        yield z ^ (z >> 31)


def seeded_fixture(case, binary):
    field, m, k, n, seed_a, seed_b = case
    order = 1 << (field.bit_length() - 1) if binary else field

    def draw(seed, length):
        generator = splitmix(seed)
        return tuple(next(generator) % order for _ in range(length))

    a, b = draw(seed_a, m * k), draw(seed_b, k * n)
    return a, b, scalar_product(a, b, field, m, k, n, binary)


def check(rust, references_by_field, family, invoke=run):
    binary = family is FieldFamily.BINARY
    for _, (case, expected) in fixtures(rust, family, grid(rust, family, invoke), invoke):
        field, m, k, n, _, _ = case
        references = references_by_field.get(field, ())
        for reference in references:
            matrices = tuple(integers(row) for row in invoke(reference, family.value + "-smoke", *case))
            if matrices != expected:
                raise ValueError(f"{reference} and gf2 entries differ: {case}")
        label = f"binary modulus {field:#x}" if binary else f"GF({field})"
        print(f"{label} {m}x{k}x{n}: exact inputs and product across {len(references)} references")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust", help="compiled fieldmatrix_gemm benchmark")
    parser.add_argument("references", nargs="*", help="prime reference executables")
    for name in ("fflas", "m4ri", "m4rie", "ntl"):
        parser.add_argument(f"--{name}", help=f"compiled {name} driver for all its fields")
    args = parser.parse_args()
    if not any((args.references, args.fflas, args.m4ri, args.m4rie, args.ntl)):
        parser.error("provide a reference executable")
    primes = tuple(dict.fromkeys(
        [*args.references, *filter(None, (args.fflas, args.ntl))]
    ))
    prime_references = dict.fromkeys(SHARED_PRIMES, primes)
    if args.fflas:
        prime_references.update({p.modulus: (args.fflas,) for p in PRIMES if p.scope is ComparisonScope.FFLAS})
    check(args.rust, prime_references, FieldFamily.PRIME)
    binary = {
        2: list(filter(None, (args.m4ri,))),
        **dict.fromkeys(M4RIE_FIELDS, list(filter(None, (args.m4rie,)))),
        0x100008299: list(filter(None, (args.ntl,))),
    }
    check(args.rust, binary, FieldFamily.BINARY)
