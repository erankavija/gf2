// Paired with the Rust bitpoly benchmark for @/issue/17981ce0 and @/issue/9a8426f9.
// It builds against any NTL installation; run.sh labels each build's rows.

#include "cell_args.h"
#include "seed_helpers.h"

#include <NTL/GF2X.h>
#include <NTL/GF2XFactoring.h>

#include <chrono>
#include <cstdio>
#include <fstream>
#include <iostream>
#include <iterator>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

static NTL::GF2X polynomial(long degree, uint64_t seed) {
    std::vector<unsigned char> bytes((degree / 64 + 1) * 8);
    for (size_t i = 0; i < bytes.size(); i += 8) {
        uint64_t word = gf2_bench_splitmix64(&seed);
        if (i + 8 == bytes.size()) {
            const uint64_t lead = uint64_t{1} << (degree % 64);
            word = (word & (lead - 1)) | lead;
        }
        for (size_t j = 0; j < 8; ++j) {
            bytes[i + j] = static_cast<unsigned char>(word >> (8 * j));
        }
    }
    return NTL::GF2XFromBytes(bytes.data(), static_cast<long>(bytes.size()));
}

static void dump(std::ostream& out, const NTL::GF2X& poly) {
    const long words = (NTL::deg(poly) + 64) / 64;
    std::vector<unsigned char> bytes(words * 8);
    if (words != 0) {
        NTL::BytesFromGF2X(bytes.data(), poly, static_cast<long>(bytes.size()));
    }
    for (size_t i = 0; i < bytes.size(); i += 8) {
        uint64_t word = 0;
        for (size_t j = 0; j < 8; ++j) {
            word |= uint64_t{bytes[i + j]} << (8 * j);
        }
        if (i != 0) out << ' ';
        out << word;
    }
    out << '\n';
}

static int usage() {
    std::fprintf(stderr,
        "usage: ntl_bitpoly_bench --bitpoly-smoke gcd|extended_gcd DEGREE --seed UINT64\n"
        "       ntl_bitpoly_bench --bitpoly-cell gcd|extended_gcd DEGREE --seed UINT64 --expected FILE\n"
        "       ntl_bitpoly_bench --bitpoly-smoke is_irreducible DEGREE --middle K\n"
        "       ntl_bitpoly_bench --bitpoly-cell is_irreducible DEGREE --middle K --expected FILE\n");
    return 2;
}

int main(int argc, char** argv) {
    if (argc != 6 && argc != 8) return usage();
    const std::string_view mode = argv[1], op = argv[2];
    const bool smoke = mode == "--bitpoly-smoke" && argc == 6;
    const bool paired = mode == "--bitpoly-cell" && argc == 8 && std::string_view(argv[6]) == "--expected";
    const bool trinomial = op == "is_irreducible";
    uint64_t degree, value;
    if ((!paired && !smoke) ||
        (op != "gcd" && op != "extended_gcd" && !trinomial) ||
        std::string_view(argv[4]) != (trinomial ? "--middle" : "--seed") ||
        !cell_arg_u64(argv[3], &degree) || degree > 1000000 ||
        !cell_arg_u64(argv[5], &value) || (trinomial && (value == 0 || value >= degree))) {
        return usage();
    }

    std::vector<NTL::GF2X> polys;
    long verdict = -1;
    long long ns;
    if (trinomial) {
        NTL::GF2X f;
        NTL::SetCoeff(f, static_cast<long>(degree));
        NTL::SetCoeff(f, static_cast<long>(value));
        NTL::SetCoeff(f, 0);
        const auto start = std::chrono::steady_clock::now();
        verdict = NTL::IterIrredTest(f);
        ns = std::chrono::duration_cast<std::chrono::nanoseconds>(
            std::chrono::steady_clock::now() - start).count();
        polys.push_back(f);
    } else {
        uint64_t state = value;
        const auto a = polynomial(static_cast<long>(degree), gf2_bench_splitmix64(&state));
        const auto b = polynomial(static_cast<long>(degree), gf2_bench_splitmix64(&state));
        NTL::GF2X d, s, t;
        const bool extended = op == "extended_gcd";
        const auto start = std::chrono::steady_clock::now();
        if (extended) {
            NTL::XGCD(d, s, t, a, b);
        } else {
            NTL::GCD(d, a, b);
        }
        ns = std::chrono::duration_cast<std::chrono::nanoseconds>(
            std::chrono::steady_clock::now() - start).count();

        if (extended && s * a + t * b != d) {
            std::fprintf(stderr, "NTL Bézout identity failed at degree %" PRIu64 ", seed %" PRIu64 "\n",
                degree, value);
            return 1;
        }
        polys = {a, b, d};
    }

    std::ostringstream actual;
    for (const auto& poly : polys) dump(actual, poly);
    if (verdict >= 0) actual << verdict << '\n';
    if (smoke) {
        std::cout << actual.str();
        return !std::cout.flush();
    }

    std::ifstream expected(argv[7]);
    if (!expected) {
        std::fprintf(stderr, "could not read gf2 coefficient words from %s\n", argv[7]);
        return 1;
    }
    const std::string words(std::istreambuf_iterator<char>{expected}, {});
    if (actual.str() != words) {
        std::fprintf(stderr, "gf2 and NTL outputs differ for %s at degree %" PRIu64
            ", %s %" PRIu64 "\n", argv[2], degree, argv[4] + 2, value);
        return 1;
    }
    const char* regime = !trinomial ? "dense_monic"
        : verdict ? "irreducible_trinomial" : "reducible_trinomial";
    std::printf("ntl,%s,GF(2)[x],0,%" PRIu64 ",%" PRIu64 ",%s,%" PRIu64 ",%lld,%.12g\n",
        argv[2], trinomial ? value : 0, degree, regime, trinomial ? 0 : value, ns, 1e9 / ns);
    return std::fflush(stdout) == EOF;
}
