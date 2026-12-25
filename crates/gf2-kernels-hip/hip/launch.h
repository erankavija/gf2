// The host-side kernel launch of every FFI launcher.
#pragma once

#include <hip/hip_runtime.h>

// Launches `kernel` for at least `threads` threads in blocks of `block`, on
// `stream` (nullptr for the default stream), and returns the launch's error.
// A launch reports only through the thread's last error, which keeps the code
// of an earlier failed call, such as an allocation, until it is read.
template <typename Kernel, typename... Args>
static int launch_kernel(Kernel* kernel, long long threads, unsigned int block, void* stream,
                         Args... args) {
    (void)hipGetLastError();
    hipLaunchKernelGGL(kernel, dim3((unsigned int)((threads + block - 1) / block)), dim3(block), 0,
                       static_cast<hipStream_t>(stream), args...);
    return static_cast<int>(hipGetLastError());
}
