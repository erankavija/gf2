#include "sparse_givaro.h"
#include <fflas-ffpack/fflas/fflas.h>
#include <fflas-ffpack/fflas/fflas_sparse.h>
#include <limits>
#include <optional>
#include <type_traits>

template<class F> static int run(const arm_args &a, const F &field, int workers) {
    auto raw = read_csr(&a, "A", a.rows, a.cols);
    if (a.rows > std::numeric_limits<decltype(FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>().m)>::max() ||
        a.cols > std::numeric_limits<decltype(FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>().m)>::max() ||
        raw.nnz > std::numeric_limits<decltype(FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>().m)>::max()) {
        free_csr(&raw);
        return ineligible(&a, "FFLAS CSR shape or nnz exceeds index_t");
    }
    // At timer entry both callers have sorted 64-bit CSR indices and native values.
    auto values = sparse_values(field, raw, a);
    free(raw.values);
    raw.values = nullptr;
    size_t width = operation_is(&a, ARM_SPARSE_MATVEC) ? 1 : 16;
    auto B = sparse_dense_input(field, width == 1 ? "b.bin" : "B.bin", a.cols * width, a);
    std::optional<FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>> A;
    typename F::Element_ptr C;
    auto build = [&] {
        // sparse_init builds its CSR offsets from COO row numbers.
        std::vector<uint64_t> rows;
        rows.reserve(raw.nnz);
        for (size_t r = 0; r < raw.rows; ++r)
            rows.insert(rows.end(), raw.offsets[r + 1] - raw.offsets[r], r);
        FFLAS::sparse_init(field, A.emplace(), rows.data(), raw.columns, values.data(),
                           a.rows, a.cols, raw.nnz);
        // fflas_new supplies the output alignment required by the block kernels.
        C = FFLAS::fflas_new(field, a.rows * width);
    };
    auto product = [&] {
#ifdef GFPN_PARALLEL_ENTRY
        // pfspmv opens its own team. pfspmm creates one task block per thread of
        // the team that encloses it, so the call opens that team inside the timer.
        if (width == 1)
            FFLAS::pfspmv(field, *A, B.data(), field.zero, C);
        else
            PAR_BLOCK {
                FFLAS::pfspmm(field, *A, width, B.data(), width, field.zero, C, width);
            }
#else
        if (width == 1)
            FFLAS::fspmv(field, *A, B.data(), field.zero, C);
        else
            FFLAS::fspmm(field, *A, width, B.data(), width, field.zero, C, width);
#endif
    };
    arm_sample sample{};
    do {
        if (sparse_product_call(a, sample, build, product)) {
            free_csr(&raw);
            decltype(values){}.swap(values);
            output_dir(&a);
            FILE *f = file_at(a.out, width == 1 ? "y.bin" : "C.bin", "wb");
            for (size_t i = 0; i < a.rows * width; ++i)
                SparseCoordinates<F>::write(f, field, C[i], a);
            close_file(f);
        }
    } while (sample.total_ns < a.minimum_ns);
    reply_sparse_product(a, sample, workers);
    FFLAS::fflas_delete(C);
    FFLAS::sparse_delete(*A);
    return 0;
}
int main(int argc, char **argv) {
    arm_args a = parse_args(argc, argv);
    if (!operation_is(&a, ARM_SPARSE_MATVEC) && !operation_is(&a, ARM_SPARSE_MATMAT))
        return ineligible(&a, "FFLAS sparse arm provides fspmv and fspmm only");
    int workers = sparse_workers(a);
    return sparse_field(a, [&](const auto &field) {
        using F = std::decay_t<decltype(field)>;
        if constexpr (std::is_same_v<F, SparseExtension>)
            return ineligible(&a, "FFLAS CSR initialization does not instantiate over Extension (DotProdBoundClassic)");
        else
            return run(a, field, workers);
    }, false);
}
