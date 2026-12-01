"""Read and validate the configured prime comparison fields."""
import ast
from dataclasses import dataclass
from math import isqrt
from pathlib import Path


@dataclass(frozen=True)
class Prime:
    modulus: int
    criterion: str
    label: str
    seed_salt: int
    scope: str


def load():
    text = Path(__file__).with_name("comparison-primes.inc").read_text()
    rows = tuple(Prime(*row) for row in ast.literal_eval(text.removeprefix("comparison_primes!")))
    for field in rows:
        p = field.modulus
        if not (2 <= p < 2**32) or any(p % i == 0 for i in range(2, isqrt(p) + 1)):
            raise ValueError(f"expected a prime below 2^32, got {p}")
        if field.scope not in ("fflas", "shared"):
            raise ValueError(f"unrecognized comparison scope {field.scope!r}")
    if len({field.modulus for field in rows}) != len(rows):
        raise ValueError("duplicate comparison prime")
    return rows
