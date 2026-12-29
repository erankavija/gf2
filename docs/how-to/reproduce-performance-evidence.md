# Reproduce a performance measurement

The benchmark harness and its configuration define a performance comparison.
Run the harness on the host being evaluated and keep its output below `target/`.
The batched F₃ permanent harness compares scalar, direct AVX2, and batched AVX2
kernels on deterministic fixtures; it requires an x86-64 CPU with AVX2.
Every other harness, with its configuration and command, is listed in
[Performance evidence](../reference/performance-evidence.md); the steps below
show the sequence on this one.

## Build and check the harness

From the repository root, build the release harness and run its untimed
configuration checks:

```sh
cargo bench -p permanent-benchmarks \
    --bench batched_f3_permanent --features simd,test-support -- --self-check
```

The configuration checks cover the size set, batch width, and fixture-seed
derivation. Before timing a size, the harness verifies that all three backends
return equal permanents on the same fixture.

## Prepare the host

A stated result needs a quiet host with a fixed core clock. Both belong to the
host: run the measurement with nothing else on the machine, and set the cpufreq
policy of the measured CPUs, for example to the `performance` governor, before
timing. Record the policy with the result.

## Run a measurement

Run the following command from the repository root:

```sh
bash experiments/permanent-benchmarks/run.sh --window --execution 1 --repetitions 5 \
    --target-ms 250 --output target/benchmarks/f3-repro.csv
```

The wrapper pins the command to the `taskset -c` CPU list in `GF2_CCX1_CPUS`,
which defaults to one thread per physical core in the largest available L3
group within the inherited affinity. Equal groups favor the highest starting
CPU. With no L3 information the wrapper selects one core. To choose another
group, set the list in the command, for example
`GF2_CCX1_CPUS=0-5 bash experiments/permanent-benchmarks/run.sh --window ...`.
The output records the execution identity, fixture seeds, backends, matrix
counts, and elapsed times. The source revision is a pointer for rebuilding.
Compare pooled rates for each size by dividing each backend's total matrix
count by its total elapsed time. Ratios depend on the measured host and build.

For a short indication, omit `--window`; see the
[permanent harness](../../experiments/permanent-benchmarks/README.md).
Keep the labelled report beside the CSV.

## Build AFF3CT

Set `GF2_AFF3CT_ROOT` to the absolute path of an AFF3CT v4.7.0 Git
checkout with its submodules. Use a fresh build directory so an earlier
cpptrace configuration cannot select another symbol backend.

```sh
cmake -S "$GF2_AFF3CT_ROOT" -B "$GF2_AFF3CT_ROOT/build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_FLAGS="-O3 -march=native -funroll-loops -faligned-new" \
    -DAFF3CT_COMPILE_STATIC_LIB=ON -DAFF3CT_COMPILE_SHARED_LIB=OFF \
    -DAFF3CT_MPI=OFF -DAFF3CT_LINK_GSL=OFF -DAFF3CT_LINK_MKL=OFF \
    -DAFF3CT_INCLUDE_SPU_LIB=ON -DSPU_STACKTRACE=ON \
    -DCPPTRACE_GET_SYMBOLS_WITH_ADDR2LINE=ON \
    -DCPPTRACE_GET_SYMBOLS_WITH_LIBDWARF=OFF
cmake --build "$GF2_AFF3CT_ROOT/build" --target aff3ct-static-lib cpptrace-lib
```

AFF3CT compiles its inter-frame flooding, vertical-layered and AMS decoders only
with `-faligned-new`. The LDPC decoder harness reports each of these
configurations as failed when the archive lacks it.

The [shared build code](../../experiments/common/aff3ct.rs) compiles the
C++17 adapters with `-O3 -march=native -DNDEBUG` and the archive's feature
definitions. Both harnesses link the staged archives
`$GF2_AFF3CT_ROOT/build/lib/libaff3ct-4.7.0.a` and
`$GF2_AFF3CT_ROOT/build/lib/streampu/lib/cpptrace/lib/libcpptrace.a` with
`libdl` and `libstdc++` on GNU/Linux.
StreamPU uses `addr2line` for stack traces, so this build needs no libdwarf,
zlib or zstd. The Rust toolchain supplies its usual system links
(`gcc_s`, `util`, `rt`, `pthread`, `m`, `dl` and `c` on x86-64 GNU/Linux).
The encoder harness also links `libm4ri` or `libitpp` when
`GF2_M4RI_ROOT` or `GF2_ITPP_ROOT`, respectively, names an install prefix.
