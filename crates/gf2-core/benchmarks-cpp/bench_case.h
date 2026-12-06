// Per-case setup shared by the reference benchmarks.
#pragma once

#include <cstdlib>
#include <cstring>

// A case's seed depends on its identity alone, so its operands do not depend
// on the cases that ran before it.
inline long case_seed(int rows, int cols) {
    return static_cast<long>(rows) * 65537L + cols;
}

// M4RI draws matrix bits from libc random().
inline void seed_case(int rows, int cols) {
    srandom(static_cast<unsigned>(case_seed(rows, cols)));
}

// `--smoke` runs each benchmark's smallest case once.
inline bool smoke_mode(int argc, char* argv[]) {
    return argc > 1 && std::strcmp(argv[1], "--smoke") == 0;
}
