# Batched F₃ permanent comparison

For a short indication on an AVX2 host, run from the repository root with a
fresh output path.

```sh
bash experiments/permanent-benchmarks/run.sh --repetitions 1 --target-ms 10 \
    --output target/benchmarks/f3-indication.csv
```

`run.sh --window` before the other arguments pins the run to one L3 group
and labels it a window result, which needs a quiet host the caller arranges.
Each invocation
that adds rows reports the host, mode, CSV path, half-open byte range, command
and exit status on stderr and in `<output>.report`. This diagnostic keeps
repeated appends identifiable. Keep indications and window runs in separate
CSVs. Paths are relative to the repository root unless absolute.

The harness calibrates calls per backend and size before timing repetitions.
Divide total matrices by total elapsed time to pool rates. See the
[comparison procedure](../../docs/reference/performance-evidence.md#f3-permanent-batched-avx2)
for the window schedule and ratios.
