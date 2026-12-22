# Exact Hamming spectra benchmarks

[fixtures.py](fixtures.py) defines the seeded systematic matrices for
@/issue/3378e9fc. Each line contains the field order, length, seed, rows,
primal weights and dual weights. The generator expands every basis
combination and extracts the dual coefficients by binomial expansion.
[test_references.py](test_references.py) pins the canonical corpus digest
and checks small spectra by enumerating the ambient space.

Run from the checkout root with an external directory in `work` and
Python 3.11 or later. The campaign driver uses NumPy.

```sh
tool=dev/tools/weight
python "$tool/test_references.py"
python "$tool/fixtures.py" > "$work/fixtures"
python "$tool/references.py" --list
python "$tool/campaign.py" --help
python "$tool/campaign.py" --inventory 1 2 4 > "$work/arms"
```

[The campaign driver](campaign.py) projects the supported field orders
and operations from the reference registry. Add separate commands for
standalone competitors. Pin the scripts and dynamically linked arithmetic
libraries in the configuration's `files`. Keep both configurations and logs
outside the checkout. Restrict short indications to a few pinned cores.
A result needs a quiet host, which the caller arranges.

## Native workers

These commands target a 64-bit Linux host with FLINT 3.6.0 and NTL 11.6.0
built with GMP and threads. Set the executable paths in the driver's
environment.

```sh
export WEIGHT_FLINT="$work/flint" WEIGHT_NTL="$work/ntl" WEIGHT_LEON="$work/leon"
c++ -std=c++17 -O3 -march=native "$tool/flint.cpp" -lflint -o "$WEIGHT_FLINT"
c++ -std=c++17 -O3 -march=native "$tool/ntl.cpp" -lntl -lgmp -o "$WEIGHT_NTL"
```

[FLINT](flint.cpp) composes two Taylor shifts with scaling and reversal.
The registry exposes the library dispatcher and individual shift algorithms.
[NTL](ntl.cpp) splits the homogeneous polynomial recursively. Each
library accepts a thread count through `references.py NAME --threads N`.

## GAP, GUAVA and Sage

Use Python with SageMath 10.10 and its libgap extension against GAP 4.16.1.
Set `OPENBLAS_NUM_THREADS=1` and `OMP_NUM_THREADS=1` for these serial
algorithms. For [GUAVA](https://gap-packages.github.io/guava/) install its
release and [SONATA](https://gap-packages.github.io/sonata/) under the GAP
package directory. For example, with `gaproot` pointing to the directory
containing GAP's sysinfo file, use an isolated GAP user installation.

```sh
export HOME="$work"
pkg="$work/.gap/pkg"
mkdir -p "$pkg"
for release in guava-3.23 sonata-2.9.8; do
    project=${release%-*}
    tag=v${release#*-}
    curl -fsSL "https://github.com/gap-packages/$project/releases/download/$tag/$release.tar.gz" -o "$work/$release"
    tar -xf "$work/$release" -C "$pkg"
done
guava="$pkg/guava-3.23"
(cd "$guava" && ./configure "$gaproot")
bash "$tool/build-leon.sh" "$guava" "$WEIGHT_LEON"
```

The Sage algorithms construct a fresh linear code inside each call.
The native binary arm calls the Cython kernel after checking rank.
The direct GAP arm receives native GAP matrices, reduces the basis and
calls the distance distribution routine. GUAVA constructs a fresh code
for enumeration. Its Krawtchouk matrix operates on the supplied histogram.
The scalar sum arm covers the fields accepted by GUAVA's scalar polynomial
routine, which checks whether `q+1` is a prime power in this release.

Sage's Leon interface launches a process per invocation. The
[resident worker](leon.c) calls the same GUAVA kernels directly, including
basis reduction, packing, table construction and output. It supports the
special binary algorithm and every distinct general packing factor allowed
by the field tables and the packed integer bound. The [build script](build-leon.sh)
pins the upstream source, widens shifts before binary packing on LP64,
initializes a slot read by the final Gray increment and releases the
binary popcount table on return.

## blcutil

For binary enumeration, download the [blcutil 1.1a archive](https://notabs.org/blcutil/blcutil_1.1a.7z).
The adapter verifies its digest and builds the supported CPU variants in
an external directory using 7-Zip, GCC and OpenMP. Use an executable path
printed by the build for each campaign arm.

```sh
python "$tool/blcutil.py" build "$archive" "$work/blcutil"
python "$tool/blcutil.py" run "$work/blcutil/blcutil-avx2" --lookup 5 5 --threads 2
```

Include the default serial route with `--lookup 0 0 --threads 1`. For
optimized routes, vary the low and middle lookup bits within the adapter's
accepted ranges, with their sum bounded by the generator rank.

## CodingTheory.jl

Use an external Julia project at `project`. Include its package manifest
and the worker script in the campaign's pinned files. The selected
CodingTheory revision imports `Oscar.field`, which Oscar 1.8.2 provides.
With Oscar 1.9.0 the package fails to load.

```sh
julia --project="$project" -e 'using Pkg; Pkg.add([PackageSpec(name="JSON3"), PackageSpec(name="Oscar", version="1.8.2"), PackageSpec(url="https://github.com/esabo/CodingTheory.git", rev="cb56c055ded0ecf199d7a5953011c7627a37952d")])'
julia --project="$project" --threads 1 "$tool/codingtheory.jl" weights
julia --project="$project" --threads 1 "$tool/codingtheory.jl" dual
```

Pass a trellis permutation trial count after `weights` to select the
explicit trellis route. Use `weights fq` for the default algorithm with
the general prime-field representation or `weights 0 fq` for a trellis
with zero permutation trials. Run `test_codingtheory.jl` in the same project
to check these selections. The default prime-field representation is Nemo's native
one. Sweep Julia threads through the runtime option.

## Resident protocol

Each worker emits a JSON identity line with name, version, threads,
executable path and SHA-256 digest. Send one request per line with a
`fixture` object from the generator and a positive integer `batch`.
The reply contains integer `ns` for the whole batch and `bins` in
increasing weight order. Native input construction, startup, serialization
and checking are outside the measured operation. Each repetition consumes
a fresh input and produces a full vector. A mismatch fails the run.
For a focused availability and correctness check, pipe a request to an
individual runner on a pinned core.

```sh
head -n 1 "$work/fixtures" | sed 's/^/{"batch":2,"fixture":/;s/$/}/' |
    taskset -c "$core" python "$tool/references.py" sage-binary
```

## Window comparison

[The window driver](window.py) uses the frozen corpus and external builds
in `$GF2_EXT_ROOT/3378e9fc/inputs`. Use `$GF2_EXT_ROOT/3378e9fc/inputs/weight.jsonl` for the corpus, the
Julia project `oscar18-pinned` and the OpenCL source `weightDistribution.cl`.
Use the sibling `julia` directory for Julia and its depot. Install GUAVA
and SONATA with the inputs directory as HOME. Place the MIT-licensed
[PyLinearCode](https://github.com/yanglimath/pylinearcode) checkout at
revision `1c709505457033eba1621d4fd48eba810ddc81d0` [PyLinearCode2026] under
`$GF2_EXT_ROOT/e44ed89d/pylinearcode`. Its MacWilliams routine receives
a sparse histogram and its enumerator constructs a fresh code per call.

Build the resident gf2 runner before the comparison. The calling thread joins
the Rayon pool and counts toward its size.

```sh
RUSTFLAGS='-C target-cpu=native' cargo build -p gf2-coding --features parallel --release --example weight_benchmark
out="$GF2_EXT_ROOT/e44ed89d"
cp target/release/examples/weight_benchmark "$out/"
taskset -c 0,1 python dev/tools/weight/window.py "$out/weight_benchmark" "$out/indication" --devices 2 --indication
```

The indication uses a subset of the CPU references. A result run
uses the same driver without `--indication` and a separate output
directory, on a quiet host as the only holder of the GPUs, which the
caller arranges. Set `--devices` to the number of OpenCL
GPUs. The screen makes one warmup and seven single calls per configuration
and input. It selects the lowest median gf2 configuration and retains
every reference whose minimum is at most the smallest reference maximum.
This includes the fastest observed reference and every overlapping range.
The Julia screen shares a process across options for each thread count.

Every binary enumeration cell includes the union of binary reference
finalists. Resident OpenMP workers can keep spinning after a call. Before
each binary timing the driver waits 10 ms for the previous team to park
and warms the next team with eight fresh calls. Each timed batch contains
64 binary enumerations, two nonbinary enumerations or eight transforms,
equally for every participant in that cell.

To repeat the paired experiment with a rebuilt gf2 runner, pass
`--finalists "$previous/paired.jsonl"` and use a new output directory.
This preserves the selected thread counts and references. Recheck that
the reference programs, dependencies and screening conditions are unchanged.
All paired measurements are fresh. The selected configuration
identifies cells by field order, length and seed. Repeat the command with
the same output directory to resume at the next configuration or paired
block. The screen records all candidates in `$output/screen.jsonl`. The independent
experiment records its configuration and timings in `$output/paired.jsonl`.
