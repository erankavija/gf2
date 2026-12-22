# blcutil OpenCL weight distributions

The [resident OpenCL worker](blcutil_opencl.cpp) uses the GPL-3.0-or-later
kernel from [blcutil 1.1](https://notabs.org/blcutil/blcutil_1.1.7z).
The [1.1a archive](https://notabs.org/blcutil/blcutil_1.1a.7z) has the
same kernel and OpenCL host source. The worker verifies the kernel digest
before adapting it. Use a Linux host with OpenCL 1.2, the OpenCL C++
bindings, JsonCpp, OpenSSL and 7-Zip. Set `work` to an external directory,
`rocm` to the ROCm prefix and `core` to a CPU for a short pinned indication.

```sh
tool=dev/tools/weight
curl -fsSL -A 'Mozilla/5.0 (X11; Linux x86_64)' -H 'Accept: application/octet-stream' \
    https://notabs.org/blcutil/blcutil_1.1.7z -o "$work/blcutil_1.1.7z"
7z x -so "$work/blcutil_1.1.7z" blcutil_1.1/opencl/weightDistribution.cl > "$work/kernel"
c++ -std=c++17 -O3 -march=native -isystem "$rocm/include" "$tool/blcutil_opencl.cpp" \
    -lOpenCL -ljsoncpp -lcrypto -o "$work/blcutil-opencl"
taskset -c "$core" python "$tool/check_opencl.py" \
    "$work/blcutil-opencl" "$work/kernel" 0 8 4 16 0
```

For the [campaign](campaign.py) use the last line's worker command as
an arm for binary weights. The campaign's resident workers share
the GPU for its entire run; the caller arranges that the campaign is its only holder. The positional arguments
after the kernel are the GPU ordinal across OpenCL platforms, low and
middle lookup widths, global work-item count and local work-group size.
GPU numbering starts at zero. The example uses the upstream rank-16
launch. Sweep powers of two for the global count. Its base-two logarithm
plus both lookup widths must fit the rank. Each lookup table uses 32 bytes
per entry and must fit the device's constant buffer. The local size is a
supported divisor of the global count, or zero for the runtime's choice.

The benchmark covers systematic binary generators of length at most 64
and rank at most 30, so one launch enumerates the space without wrapping
a 32-bit counter. The context, command queue and shape-specific compiled
program stay resident. The worker times the identity-minor rank check,
lookup generation, buffer creation and transfers, kernel setup, execution
and blocking readback of every bin. The output buffer starts at zero and
permits atomic read-modify-write. One work item per group clears the shared
subtotals before the original barrier, avoiding concurrent writes to the
same locations. The worker records digests of the original and adapted
kernel and verifies all bins after every batch.
