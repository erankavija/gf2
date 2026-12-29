#include "../ext/protocol.h"
#include <cassert>
#include <initializer_list>

int main() {
    {
        arm_args args{};
        args.operation = ARM_SPARSE_MATVEC;
        args.minimum_ns = 1;
        arm_sample sample{};
        int event = 0;
        auto clock = [&] {
            assert(event == 0 || event == 3 || event == 5 || event == 7);
            return uint64_t(++event);
        };
        auto build = [&] { assert(++event == 2); };
        auto product = [&] {
            ++event;
            assert(event == 3 || event == 7);
        };
        assert(sparse_product_call(args, sample, build, product, clock));
        assert(++event == 5); // The caller handles the first output here.
        assert(!sparse_product_call(args, sample, build, product, clock));
        assert(event == 8);
    }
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
    /* A warm-up is kept out of the mean and followed by at least one timed call, on any
       operation and however long the calls are against the floor. */
    for (arm_operation op : {ARM_GEMM, ARM_INV, ARM_SPARSE_MATVEC}) {
        struct {
            uint64_t elapsed[4];
            size_t timed;
            uint64_t total;
        } cases[] = {{{17, 4, 4, 4}, 3, 12}, {{100, 50}, 1, 50}, {{1, 10}, 1, 10}};
        for (auto &c : cases) {
            arm_args args{};
            args.operation = op;
            args.warmup = 1;
            args.minimum_ns = 10;
            arm_sample sample{};
            size_t calls = 0, outputs = 0;
            do {
                if (record_call(&args, &sample, c.elapsed[calls++]))
                    ++outputs;
            } while (sample.total_ns < args.minimum_ns);
            assert(outputs == 1 && calls == c.timed + 1);
            assert(sample.calls == c.timed && sample.total_ns == c.total);
            assert(sample.cold_ns == c.elapsed[0]);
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
