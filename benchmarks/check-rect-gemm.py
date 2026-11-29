#!/usr/bin/env python3
"""Check paired Rust and reference rectangular GEMM cells without timing them."""

import argparse
import os
import subprocess


def run(binary, mode, *args):
    env = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1")
    return subprocess.check_output(
        [binary, mode, *map(str, args)], env=env, text=True, timeout=30
    ).splitlines()


def integers(text, separator=None):
    return tuple(map(int, text.split(separator)))


SHARED_PRIMES = (7, 251, 65521, 2147483647)
BINARY_FIELDS = (2, 0x13, 0x11D, 0x1002D, 0x100008299)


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


def check(rust, references_by_field, binary, invoke=run):
    mode = "--rect-binary" if binary else "--rect"
    listed = [integers(line, ",") for line in invoke(rust, mode + "-list")]
    fields = BINARY_FIELDS if binary else (*SHARED_PRIMES, 31)
    expected = {(field, 1024, 1024, n) for field in fields for n in (8, 32)}
    if len(listed) != len(expected) or {cell[:4] for cell in listed} != expected:
        raise ValueError(f"unexpected paired grid: {listed}")

    fixtures = invoke(rust, mode + "-smoke")
    for full, fixture in zip(listed, fixtures, strict=True):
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
        references = references_by_field.get(field, ())
        for reference in references:
            matrices = tuple(integers(row) for row in invoke(reference, mode + "-smoke", *case))
            if matrices != (a, b, c):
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
        prime_references[31] = (args.fflas,)
    check(args.rust, prime_references, False)
    binary = {
        field: [reference]
        for field, reference in zip(
            BINARY_FIELDS, (args.m4ri, args.m4rie, args.m4rie, args.m4rie, args.ntl), strict=True
        )
        if reference
    }
    check(args.rust, binary, True)
