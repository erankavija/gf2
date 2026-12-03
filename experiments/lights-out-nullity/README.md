# Lights Out nullity campaign

The harness for @/issue/f277809b computes the nullity of the Lights Out toggle
matrix on an $n \times n$ grid. Sutner's formula takes the degree of the gcd
of $f_{n+1}(x)$ and $f_{n+1}(x+1)$, where $f_i$ is the binary Fibonacci
polynomial. The experiment supplies the coefficients and uses
`gf2_core::BitPoly` for the translation and gcd. Boyles gives the formula and
the conjectures evaluated here (`@/citation/Boyles2022`). The published nullity
values are listed in OEIS A159257 (`@/citation/Oeis2026a`).

Build the executable with `cargo build --release -p lights-out-nullity`. On
Linux it reads the hostname from procfs and the CPU model and topology through
the shared experiment observer. Set `bfile` to the path of a local copy of the
A159257 b-file and pass an output directory outside the checkout.

```bash
out=$(mktemp -d)
exe=target/release/lights-out-nullity
"$exe" --output "$out" check-bfile "$bfile"
"$exe" --output "$out" conjecture-5-1 --min-k 9 --max-k 12
"$exe" --output "$out" powers --max-base 2001 --cube-max-side 13000000
"$exe" --output "$out" primes --max-prime 3511
```

Each completed invocation appends one JSON record to the execution log in
the output directory. It records the running executable's SHA-256 digest,
command and bounds, hostname, CPU model, physical core and logical thread counts,
and Rayon worker count. The computation draws no random numbers, so the seed
is null. Set `RAYON_NUM_THREADS` to choose a worker count. The rows and mismatch
lists are ordered by side, exponent, base, or prime as appropriate and are
independent of worker count.

- `check-bfile` requires each side in the selected range once and in order.
  It records the input SHA-256 digest, expected and actual values, and
  mismatching sides. A mismatch is recorded before the command exits nonzero.
- `conjecture-5-1` records each exponent, side, and nullity and lists the
  exponents where the nullity differs from two.
- `powers` records the base and square results for every odd base in the
  range, and the cube result when its side meets the inclusive bound. Its
  square and cube mismatch lists include all differing bases. The rows mark
  divisibility by 21 so the lists can be restricted to the conjecture's domain.
- `primes` records the base and square results for each prime and marks
  Wieferich primes by modular exponentiation. The counterexample list includes
  differing results for primes in the claim's domain.

Split a sweep into bounded runs using its inclusive lower and upper flags.
Use `--min-side` and `--max-side` for the b-file, `--min-k` and `--max-k` for
Conjecture 5.1, `--min-base` and `--max-base` for powers, and `--min-prime` and
`--max-prime` for primes. Reuse the output directory so the runs share one
append-only log. After an interruption, repeat the first range without a
completed record.
