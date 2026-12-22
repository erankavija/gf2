// One FLINT, NTL or FFPACK call on a binary fixture: `<exe> [--route R] <operation> <fixture>`.
// Prints `<ns> <length> <coefficients>`, coefficients ascending. Loading and
// coefficient extraction stay outside the timed call.
#include <chrono>
#include <cstdint>
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>

#if defined(USE_FLINT)
#include <flint/flint.h>
#include <flint/nmod_mat.h>
#include <flint/nmod_poly.h>
#elif defined(USE_NTL)
#include <NTL/BasicThreadPool.h>
#include <NTL/mat_poly_lzz_p.h>
#else
#include <givaro/modular.h>
#include <givaro/givpoly1.h>
#include <fflas-ffpack/fflas/fflas.h>
#include <fflas-ffpack/ffpack/ffpack.h>
#endif

namespace {

template <class Call> long elapsed_ns(Call call) {
    using namespace std::chrono;
    auto t = steady_clock::now();
    call();
    return duration_cast<nanoseconds>(steady_clock::now() - t).count();
}

template <class Get> void emit(long ns, long length, Get get) {
    std::string bits;
    for (long i = 0; i < length; ++i) {
        auto x = get(i);
        if (x != 0 && x != 1) throw std::runtime_error("non-binary residue");
        bits += x == 1 ? '1' : '0';
    }
    std::cout << ns << ' ' << length << ' ' << bits << '\n';
}

std::vector<std::string> read_fixture(const char* path) {
    std::ifstream in(path);
    if (!in) throw std::runtime_error("cannot open fixture");
    std::vector<std::string> rows;
    for (std::string row; std::getline(in, row);) rows.push_back(row);
    for (auto& row : rows)
        if (row.size() != rows.size() || row.find_first_not_of("01") != std::string::npos)
            throw std::runtime_error("fixture is not a square binary matrix");
    return rows;
}

}  // namespace

int main(int argc, char** argv) try {
    std::string route = "auto";
    int arg = 1;
    if (argc == 5 && std::string(argv[1]) == "--route") {
        route = argv[2];
        arg = 3;
    } else if (argc != 3) {
        std::cerr << "usage: " << argv[0] << " [--route R] <operation> <fixture>\n";
        return 2;
    }
    const std::string op = argv[arg];
    const auto rows = read_fixture(argv[arg + 1]);
    const long n = long(rows.size());
    auto bit = [&](long i, long j) { return long(rows[i][j] - '0'); };
#if defined(USE_FLINT)
    if (route != "auto" || (op != "charpoly" && op != "minpoly")) return 2;
    flint_set_num_threads(1);
    nmod_mat_t A;
    nmod_poly_t p;
    nmod_mat_init(A, n, n, 2);
    nmod_poly_init(p, 2);
    for (long i = 0; i < n; ++i)
        for (long j = 0; j < n; ++j) nmod_mat_entry(A, i, j) = bit(i, j);
    // Neither call modifies A.
    auto fn = op == "charpoly" ? nmod_mat_charpoly : nmod_mat_minpoly;
    auto ns = elapsed_ns([&] { fn(p, A); });
    emit(ns, nmod_poly_length(p), [&](long i) { return nmod_poly_get_coeff_ui(p, i); });
    nmod_poly_clear(p);
    nmod_mat_clear(A);
#elif defined(USE_NTL)
    if (route != "auto" || op != "charpoly") return 2;
    NTL::SetNumThreads(1);
    NTL::zz_p::init(2);
    NTL::mat_zz_p A;
    A.SetDims(n, n);
    for (long i = 0; i < n; ++i)
        for (long j = 0; j < n; ++j) A[i][j] = NTL::to_zz_p(bit(i, j));
    // CharPoly takes A by const reference.
    NTL::zz_pX p;
    auto ns = elapsed_ns([&] { NTL::CharPoly(p, A); });
    emit(ns, NTL::deg(p) + 1, [&](long i) { return NTL::rep(NTL::coeff(p, i)); });
#else
    if (op != "charpoly") return 2;
    using Field = Givaro::Modular<CARRIER>;
    using Ring = Givaro::Poly1Dom<Field>;
    FFPACK::FFPACK_CHARPOLY_TAG tag;
    if (route == "auto") tag = FFPACK::FfpackAuto;
    else if (route == "kg") tag = FFPACK::FfpackKG;
    else if (route == "kgfastg") tag = FFPACK::FfpackKGFastG;
    else if (route == "hybrid") tag = FFPACK::FfpackHybrid;
    else if (route == "danilevski") tag = FFPACK::FfpackDanilevski;
    else if (route == "arithprog") tag = FFPACK::FfpackArithProg;
    else return 2;
    Field F(2);
    Ring R(F);
    Field::RandIter random(F, 12345);
    Field::Element_ptr A = FFLAS::fflas_new(F, n * n);
    for (long i = 0; i < n; ++i)
        for (long j = 0; j < n; ++j) F.init(A[i * n + j], bit(i, j));
    // CharPoly overwrites its input; the timed call includes the preserving copy.
    Field::Element_ptr work = FFLAS::fflas_new(F, n * n);
    Ring::Element p;
    auto ns = elapsed_ns([&] {
        FFLAS::fassign(F, n, n, A, n, work, n);
        FFPACK::CharPoly(R, p, n, work, n, random, tag);
    });
    emit(ns, long(p.size()), [&](long i) { return long(p[i]); });
    FFLAS::fflas_delete(work);
    FFLAS::fflas_delete(A);
#endif
    return 0;
} catch (const std::exception& e) {
    std::cerr << "error: " << e.what() << '\n';
    return 1;
}
