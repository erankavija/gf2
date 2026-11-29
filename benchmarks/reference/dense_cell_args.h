#ifndef GF2_BENCH_DENSE_CELL_ARGS_H
#define GF2_BENCH_DENSE_CELL_ARGS_H

#include "cell_args.h"

enum { DENSE_CELL_MAX_ORDER = 4096 };

/* Parse FIELD_ID and N. The driver decides which fields and operations it
 * supports. Return 0 on malformed arguments, leaving outputs unchanged. */
static inline int dense_cell_parse(const char* field, const char* order,
                                   uint64_t* field_id, size_t* n) {
    uint64_t field_value, order_value;
    if (!cell_arg_u64(field, &field_value) || field_value == 0 ||
        field_value > UINT64_C(0x100008299) ||
        !cell_arg_u64(order, &order_value) || order_value == 0 ||
        order_value > DENSE_CELL_MAX_ORDER) {
        return 0;
    }
    *field_id = field_value;
    *n = (size_t)order_value;
    return 1;
}

#endif
