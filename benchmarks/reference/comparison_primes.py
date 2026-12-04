"""Read and validate the configured prime comparison fields."""
import ast
from dataclasses import dataclass
from enum import Enum
from math import isqrt
from pathlib import Path


class ComparisonScope(Enum):
    SHARED = "shared"
    FFLAS = "fflas"


@dataclass(frozen=True)
class Prime:
    modulus: int
    criterion: str
    label: str
    seed_salt: int
    scope: ComparisonScope


def load(path=Path(__file__).with_name("comparison-primes.inc")):
    text = path.read_text()
    rows = tuple(
        Prime(modulus, criterion, label, salt, ComparisonScope(scope))
        for modulus, criterion, label, salt, scope
        in ast.literal_eval(text.removeprefix("comparison_primes!"))
    )
    for field in rows:
        p = field.modulus
        if not (2 <= p < 2**32) or any(p % i == 0 for i in range(2, isqrt(p) + 1)):
            raise ValueError(f"expected a prime below 2^32, got {p}")
    if not rows:
        raise ValueError(f"no comparison primes in {path}")
    if len({field.modulus for field in rows}) != len(rows):
        raise ValueError("duplicate comparison prime")
    return rows
