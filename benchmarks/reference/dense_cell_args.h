#ifndef GF2_BENCH_DENSE_CELL_ARGS_H
#define GF2_BENCH_DENSE_CELL_ARGS_H

#include <stdlib.h>

#include "cell_args.h"

enum { DENSE_CELL_MAX_ORDER = 4096 };
#define DENSE_CELL_DEFAULT_SEED UINT64_C(0xC0FFEE)

/* Native loops report the launcher deadline while legacy runs use 30 s. */
static inline uint64_t reference_cell_budget_ns(void) {
    const char* input = getenv("GF2_REFERENCE_BUDGET_S");
    if (input) {
        char* end;
        const double seconds = strtod(input, &end);
        if (!*end && seconds >= 0.000000001 && seconds < (double)UINT64_MAX / 1e9)
            return (uint64_t)(seconds * 1e9);
    }
    return UINT64_C(30000000000);
}

/* Dense cells take an effective seed directly, as decimal or 0x hex. */
static inline int dense_cell_seed_parse(const char* input, uint64_t* output) {
    if (input[0] != '0' || (input[1] != 'x' && input[1] != 'X'))
        return cell_arg_u64(input, output);
    char* end = NULL;
    errno = 0;
    const uintmax_t value = strtoumax(input, &end, 16);
    if (*end || errno || value > UINT64_MAX) return 0;
    *output = (uint64_t)value;
    return 1;
}

static inline int dense_cell_order_parse(const char* order, size_t* n) {
    uint64_t value;
    if (!cell_arg_u64(order, &value) || value == 0 || value > DENSE_CELL_MAX_ORDER) return 0;
    *n = (size_t)value;
    return 1;
}

/* Parse FIELD_ID and N. The driver decides which fields and operations it
 * supports. Return 0 on malformed arguments, leaving outputs unchanged. */
static inline int dense_cell_parse(const char* field, const char* order,
                                   uint64_t* field_id, size_t* n) {
    uint64_t field_value;
    if (!cell_arg_u64(field, &field_value) || field_value == 0 ||
        field_value > UINT64_C(0x100008299) ||
        !dense_cell_order_parse(order, n)) {
        return 0;
    }
    *field_id = field_value;
    return 1;
}

#endif
