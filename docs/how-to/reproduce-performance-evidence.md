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

Measurements hold the core clock with the cpufreq `performance` policy. The
runner records the governor, energy-performance preference, and configured
frequency range for the measured CPUs before executing the command. The final
holder restores the original policy.

The host owner installs the reviewed helper as `root:root` with mode `0755`.

```sh
install -o root -g root -m 0755 dev/scripts/gf2-core-clock /usr/local/sbin/gf2-core-clock
```

The owner uses `visudo -f /etc/sudoers.d/gf2-core-clock` to add the following
rule, replacing `USER` with the benchmark account, then checks the configuration
with `visudo -c`.

```sudoers
USER ALL=(root) NOPASSWD: /usr/local/sbin/gf2-core-clock hold, /usr/local/sbin/gf2-core-clock release
```

The wrappers refuse to measure if the helper or permission is missing or a
measured CPU fails the policy read-back. Set `GF2_CLOCK_UNHELD=1` to run with
the policy as found. The record explicitly identifies such a run as unheld.

## Schedule a measurement

Runs for stated results use the benchmark window and `dev/scripts/ccx1-bench-flock.sh`.
The window runner exports `GF2_BENCH_WINDOW=1`; the wrapper requires it.
A queue line contains a job label, worktree path relative to the clone root,
estimated minutes, and command, separated by tabs.

Use the following command as a queue entry's command, from the repository root:

```sh
dev/scripts/ccx1-bench-flock.sh \
    cargo bench -p permanent-benchmarks \
    --bench batched_f3_permanent --features simd,test-support -- --execution 1 --repetitions 5 \
    --target-ms 250 --output target/benchmarks/f3-repro.csv
```

The wrapper pins the command to the `taskset -c` CPU list in `GF2_CCX1_CPUS`,
which defaults to one thread per physical core in the largest available L3
group within the inherited affinity. Equal groups favor the highest starting
CPU. With no L3 information the wrapper selects one core. To choose another
group, set the list in the queue command, for example
`GF2_CCX1_CPUS=0-5 dev/scripts/ccx1-bench-flock.sh ...`.
The output records the execution identity, fixture seeds, backends, matrix
counts, and elapsed times. The source revision is a pointer for rebuilding.
Compare pooled rates for each size by dividing each backend's total matrix
count by its total elapsed time. Ratios depend on the measured host and build.

For a short indication outside a window, set `cpus` to the chosen CPU list and
`harness` to the release executable. Append any harness arguments to the command.

```sh
dev/scripts/with-held-clock.sh --cpus "$cpus" taskset -c "$cpus" "$harness"
```

Keep standard output with the run so it includes the same policy lines as the
window record, and label the measurement an indication.

## Build AFF3CT

Set `GF2_AFF3CT_ROOT` to the absolute path of an AFF3CT v4.7.0 Git
checkout with its submodules. Use a fresh build directory so an earlier
cpptrace configuration cannot select another symbol backend.

```sh
cmake -S "$GF2_AFF3CT_ROOT" -B "$GF2_AFF3CT_ROOT/build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_FLAGS="-O3 -march=native -funroll-loops" \
    -DAFF3CT_COMPILE_STATIC_LIB=ON -DAFF3CT_COMPILE_SHARED_LIB=OFF \
    -DAFF3CT_MPI=OFF -DAFF3CT_LINK_GSL=OFF -DAFF3CT_LINK_MKL=OFF \
    -DAFF3CT_INCLUDE_SPU_LIB=ON -DSPU_STACKTRACE=ON \
    -DCPPTRACE_GET_SYMBOLS_WITH_ADDR2LINE=ON \
    -DCPPTRACE_GET_SYMBOLS_WITH_LIBDWARF=OFF
cmake --build "$GF2_AFF3CT_ROOT/build" --target aff3ct-static-lib cpptrace-lib
```

The [shared build code](../../experiments/common/aff3ct.rs) compiles the
C++17 adapters with `-O3 -march=native -DNDEBUG` and the archive's feature
definitions. Both harnesses link the staged `libaff3ct-4.7.0.a` and
`libcpptrace.a` archives with `libdl` and `libstdc++` on GNU/Linux.
StreamPU uses `addr2line` for stack traces, so this build needs no libdwarf,
zlib or zstd. The Rust toolchain supplies its usual system links
(`gcc_s`, `util`, `rt`, `pthread`, `m`, `dl` and `c` on x86-64 GNU/Linux).
The encoder harness also links `libm4ri` or `libitpp` when
`GF2_M4RI_ROOT` or `GF2_ITPP_ROOT`, respectively, names an install prefix.
