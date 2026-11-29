#!/usr/bin/env python3
"""Check paired Rust and FFLAS rectangular GEMM cells without timing them."""

import argparse
import os
import subprocess


def run(binary, mode, *args):
    env = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1")
    return subprocess.check_output(
        [binary, mode, *map(str, args)], env=env, text=True
    ).splitlines()


def integers(text, separator=None):
    return tuple(map(int, text.split(separator)))


def check(rust, fflas):
    listed = [integers(line, ",") for line in run(rust, "--rect-list")]
    expected = {
        (prime, 1024, 1024, n)
        for prime in (7, 251, 65521, 2147483647)
        for n in (8, 32)
    }
    if len(listed) != len(expected) or {cell[:4] for cell in listed} != expected:
        raise ValueError(f"unexpected paired grid: {listed}")

    fixtures = run(rust, "--rect-smoke")
    for full, fixture in zip(listed, fixtures, strict=True):
        descriptor = fixture.split(",")
        case = tuple(map(int, descriptor[:6]))
        p, m, k, n, seed_a, seed_b = case
        if case != (full[0], 5, 33, full[3] // 4, *full[4:]):
            raise ValueError(f"fixture dimensions or seeds drifted: {case}")

        a, b, c = map(integers, descriptor[6:])
        if (len(a), len(b), len(c)) != (m * k, k * n, m * n):
            raise ValueError(f"wrong fixture lengths: {case}")
        reference = tuple(integers(row) for row in run(fflas, "--rect-smoke", *case))
        if reference != (a, b, c):
            raise ValueError(f"FFLAS and gf2 entries differ: {case}")
        scalar = tuple(
            sum(a[i * k + t] * b[t * n + j] for t in range(k)) % p
            for i in range(m)
            for j in range(n)
        )
        if c != scalar:
            raise ValueError(f"product differs from scalar modular multiplication: {case}")
        print(f"GF({p}) {m}x{k}x{n}: exact paired inputs and product")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rust", help="compiled fieldmatrix_gemm benchmark")
    parser.add_argument("fflas", help="compiled fflas_bench reference")
    args = parser.parse_args()
    check(args.rust, args.fflas)
