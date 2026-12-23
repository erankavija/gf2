#include "sparse_givaro.h"
#include <fflas-ffpack/fflas/fflas.h>
#include <fflas-ffpack/fflas/fflas_sparse.h>
#include <limits>
#include <type_traits>

template<class F> static int run(const arm_args &a, const F &field, int workers) {
    auto raw = read_csr(&a, "A", a.rows, a.cols);
    if (a.rows > std::numeric_limits<decltype(FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>().m)>::max() ||
        a.cols > std::numeric_limits<decltype(FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>().m)>::max() ||
        raw.nnz > std::numeric_limits<decltype(FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR>().m)>::max()) {
        free_csr(&raw);
        return ineligible(&a, "FFLAS CSR shape or nnz exceeds index_t");
    }
    auto values = sparse_values(field, raw, a);
    // sparse_init expects COO row numbers while building its CSR offsets.
    std::vector<uint64_t> rows(raw.nnz);
    for (size_t r = 0; r < raw.rows; ++r)
        std::fill(rows.begin() + raw.offsets[r], rows.begin() + raw.offsets[r + 1], r);
    FFLAS::Sparse<F, FFLAS::SparseMatrix_t::CSR> A;
    FFLAS::sparse_init(field, A, rows.data(), raw.columns, values.data(), a.rows, a.cols, raw.nnz);
    free_csr(&raw);
    size_t width = operation_is(&a, ARM_SPARSE_MATVEC) ? 1 : 16;
    auto B = sparse_dense_input(field, width == 1 ? "b.bin" : "B.bin", a.cols * width, a);
    // fflas_new supplies the alignment required by the sparse block kernels.
    auto C = FFLAS::fflas_new(field, a.rows * width);
    uint64_t total = 0, calls = 0;
    do {
        uint64_t start = now_ns();
#ifdef GFPN_PARALLEL_ENTRY
        // pfspmv opens its own team. pfspmm creates one task block per thread of
        // the team that encloses it, so the call opens that team inside the timer.
        if (width == 1)
            FFLAS::pfspmv(field, A, B.data(), field.zero, C);
        else
            PAR_BLOCK {
                FFLAS::pfspmm(field, A, width, B.data(), width, field.zero, C, width);
            }
#else
        if (width == 1)
            FFLAS::fspmv(field, A, B.data(), field.zero, C);
        else
            FFLAS::fspmm(field, A, width, B.data(), width, field.zero, C, width);
#endif
        uint64_t elapsed = now_ns() - start;
        total += elapsed ? elapsed : 1;
        if (++calls == 1) {
            output_dir(&a);
            FILE *f = file_at(a.out, width == 1 ? "y.bin" : "C.bin", "wb");
            for (size_t i = 0; i < a.rows * width; ++i)
                SparseCoordinates<F>::write(f, field, C[i], a);
            close_file(f);
        }
    } while (total < a.minimum_ns);
    reply(&a, calls, total, workers);
    FFLAS::fflas_delete(C);
    FFLAS::sparse_delete(A);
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
