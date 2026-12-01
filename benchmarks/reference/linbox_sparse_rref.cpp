// LinBox dense RREF of a sparse input with canonical nonzero coordinates.
#include <linbox/ring/modular.h>
#include <linbox/matrix/dense-matrix.h>
#include <linbox/matrix/sparse-matrix.h>
#include <linbox/solutions/echelon.h>
#include <givaro/gfq.h>
#include <chrono>
#include <iostream>
#include <tuple>
#include <vector>

using Field = Givaro::GFqDom<int64_t>;

// FFLAS 2.5.0's automatic Winograd helper requires bounds absent from
// GFqDom's DefaultTag. Forward only this field's sequential GEMM to
// FFLAS's field-generic classical kernel (which returns void).
namespace FFLAS {
template <>
inline Field::Element_ptr fgemm(
    const Field& field, FFLAS_TRANSPOSE ta, FFLAS_TRANSPOSE tb,
    size_t m, size_t n, size_t k, Field::Element alpha,
    Field::ConstElement_ptr a, size_t lda, Field::ConstElement_ptr b, size_t ldb,
    Field::Element beta, Field::Element_ptr c, size_t ldc, ParSeqHelper::Sequential seq) {
    MMHelper<Field, MMHelperAlgo::Classic, ModeCategories::DefaultTag> classical(field, m, k, n, seq);
    fgemm(field, ta, tb, m, n, k, alpha, a, lda, b, ldb, beta, c, ldc, classical);
    return c;
}
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    const unsigned degree = std::stoul(argv[1]);
    if (degree != 8 && degree != 16) return 2;
    const size_t samples = std::stoul(argv[2]);
    const unsigned modulus = degree == 8 ? 0x11b : 0x1002d;
    std::vector<int64_t> coefficients(degree + 1);
    for (unsigned i = 0; i <= degree; ++i) coefficients[i] = (modulus >> i) & 1;
    Field field(2, degree, coefficients);
    if (field.irreducible() != modulus) return 3;

    size_t rows, cols, nnz;
    if (!(std::cin >> rows >> cols >> nnz)) return 2;
    LinBox::SparseMatrix<Field, LinBox::SparseMatrixFormat::SparseSeq> input(field, rows, cols);
    for (size_t i = 0; i < nnz; ++i) {
        size_t row, col;
        uint64_t value;
        if (!(std::cin >> row >> col >> value) || row >= rows || col >= cols ||
            value == 0 || value >= (1ULL << degree)) return 2;
        Field::Element element;
        field.init(element, value);
        input.setEntry(row, col, element);
    }

    using Coordinate = std::tuple<size_t, size_t, uint64_t>;
    std::vector<Coordinate> first;
    size_t first_rank = 0;
    for (size_t i = 0; i <= samples; ++i) {
        const auto start = std::chrono::steady_clock::now();
        LinBox::DenseMatrix<Field> result(field, rows, cols);
        for (size_t row = 0; row < rows; ++row)
            for (const auto& entry : input[row])
                result.setEntry(row, entry.first, entry.second);
        const size_t rank = LinBox::reducedRowEchelonize(result, LinBox::Method::DenseElimination());
        std::vector<Coordinate> coordinates;
        for (size_t row = 0; row < rows; ++row) {
            for (size_t col = 0; col < cols; ++col) {
                const auto& element = result.getEntry(row, col);
                if (!field.isZero(element)) {
                    uint64_t value;
                    field.convert(value, element);
                    coordinates.emplace_back(row, col, value);
                }
            }
        }
        const auto elapsed = std::chrono::steady_clock::now() - start;
        if (i == 0) {
            std::cout << rows << ' ' << cols << ' ' << rank << ' ' << coordinates.size() << '\n';
            for (const auto& [row, col, value] : coordinates)
                std::cout << row << ' ' << col << ' ' << value << '\n';
            first = std::move(coordinates);
            first_rank = rank;
        } else {
            if (rank != first_rank || coordinates != first) return 4;
            std::cerr << std::chrono::duration_cast<std::chrono::nanoseconds>(elapsed).count() << '\n';
        }
    }
}
