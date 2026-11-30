#ifndef GF2_BENCH_CELL_ARGS_H
#define GF2_BENCH_CELL_ARGS_H

#include <errno.h>
#include <inttypes.h>
#include <stddef.h>

/* Parse a decimal uint64_t without a sign, whitespace, or trailing text. */
static inline int cell_arg_u64(const char* input, uint64_t* output) {
    if (*input < '0' || *input > '9') return 0;
    char* end = NULL;
    errno = 0;
    const uintmax_t value = strtoumax(input, &end, 10);
    if (*end || errno || value > UINT64_MAX) return 0;
    *output = (uint64_t)value;
    return 1;
}

#endif
