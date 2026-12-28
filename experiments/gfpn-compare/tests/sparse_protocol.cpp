#include "../ext/protocol.h"
#include <cassert>
#include <initializer_list>

int main() {
    for (arm_operation op : {ARM_SPARSE_MATVEC, ARM_SPARSE_MATMAT, ARM_SPARSE_MATMUL}) {
        for (uint64_t minimum : {0, 10}) {
            arm_args args{};
            args.operation = op;
            args.minimum_ns = minimum;
            arm_sample sample{};
            uint64_t elapsed[] = {17, 4, 6};
            size_t calls = 0, outputs = 0;
            do {
                assert(calls < 3);
                if (record_call(&args, &sample, elapsed[calls++]))
                    ++outputs;
            } while (sample.total_ns < minimum);
            bool steady = minimum && op != ARM_SPARSE_MATMUL;
            assert(outputs == 1);
            assert(calls == (steady ? 3 : 1));
            assert(sample.calls == (steady ? 2 : 1));
            assert(sample.total_ns == (steady ? 10 : 17));
            assert(sample.cold_ns == (op == ARM_SPARSE_MATMUL ? 0 : 17));
        }
    }
    arm_args matmul{};
    matmul.operation = ARM_SPARSE_MATMUL;
    matmul.minimum_ns = 10;
    arm_sample repeated{};
    assert(record_call(&matmul, &repeated, 4));
    assert(repeated.total_ns < matmul.minimum_ns);
    assert(!record_call(&matmul, &repeated, 6));
    assert(repeated.calls == 2 && repeated.total_ns == 10 && repeated.cold_ns == 0);
}
