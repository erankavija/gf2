"""Deterministic systematic inputs and exact reference spectra for @/issue/3378e9fc.

Each field element is x + p*y for x + y*a in the prime basis, with a²=a+1
for GF(4) and a²=2 for GF(9). SHAKE256 supplies row-major parity bytes.
"""

import hashlib
import json
from math import comb


WORKLOADS = {
    2: ((32, 64), 16),
    3: ((24, 48), 10),
    4: ((24, 40), 8),
    5: ((20, 36), 7),
    9: ((16, 28), 5),
}
SEEDS = (17, 43, 101)


def matrix(q, n, rank, seed):
    stream = hashlib.shake_256(f"gf2/{q}/{n}/{rank}/{seed}".encode("ascii"))
    size = rank * (n - rank)
    limit = 256 - 256 % q
    while True:
        parity = [x % q for x in stream.digest(size) if x < limit]
        if len(parity) >= rank * (n - rank):
            break
        size *= 2
    return [
        [int(i == j) for j in range(rank)] + parity[i * (n - rank):(i + 1) * (n - rank)]
        for i in range(rank)
    ]


def enumerate_basis(q, rows):
    """Expand a known independent basis by adjoining one row at a time."""
    p = {4: 2, 9: 3}.get(q, q)

    def arithmetic(i, j):
        y, x = divmod(i, p)
        v, u = divmod(j, p)
        addition = (x + u) % p + p * ((y + v) % p)
        constant = x * u + (1 if q == 4 else 2) * y * v
        linear = x * v + y * u + (y * v if q == 4 else 0)
        return addition, constant % p + p * (linear % p)

    add, mul = [
        [[arithmetic(x, y)[op] for y in range(q)] for x in range(q)]
        for op in (0, 1)
    ]
    n = len(rows[0])
    words = [bytes(n)]
    for row in rows:
        base = len(words)
        for scalar in range(1, q):
            shifts = [add[mul[scalar][x]] for x in row]
            for i in range(base):
                words.append(bytes(table[x] for table, x in zip(shifts, words[i])))
    bins = [0] * (n + 1)
    for word in words:
        bins[n - word.count(0)] += 1
    return bins


def transform(q, bins):
    """Extract coefficients by direct binomial expansion in the integers."""
    n = len(bins) - 1
    size = sum(bins)
    result = [0] * (n + 1)
    for u, count in enumerate(bins):
        if count:
            for i in range(u + 1):
                scale = count * comb(u, i) * (-1)**i
                for j in range(n - u + 1):
                    result[i + j] += scale * comb(n - u, j) * (q - 1)**j
    if any(v < 0 or v % size for v in result):
        raise ValueError("invalid dual spectrum")
    return [v // size for v in result]


def fixture(q, n, rank, seed):
    rows = matrix(q, n, rank, seed)
    weights = enumerate_basis(q, rows)
    return dict(q=q, n=n, seed=seed, rows=rows, weights=weights, dual=transform(q, weights))


def cases():
    for q, (lengths, rank) in WORKLOADS.items():
        for n in lengths:
            for seed in SEEDS:
                yield fixture(q, n, rank, seed)


def canonical(case):
    return json.dumps(case, sort_keys=True, separators=(",", ":"))


if __name__ == "__main__":
    for case in cases():
        print(canonical(case))
