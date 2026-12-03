// Paired with the Rust bitpoly benchmark for @/issue/17981ce0.

#include "cell_args.h"
#include "seed_helpers.h"

#include <NTL/GF2X.h>

#include <chrono>
#include <cstdio>
#include <fstream>
#include <iostream>
#include <iterator>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

#ifndef NTL_GF2X_LIB
#error "ntl_bitpoly_bench requires NTL built with NTL_GF2X_LIB=on"
#endif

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
        "       ntl_bitpoly_bench --bitpoly-cell gcd|extended_gcd DEGREE --seed UINT64 --expected FILE\n");
    return 2;
}

int main(int argc, char** argv) {
    if (argc != 6 && argc != 8) return usage();
    const std::string_view mode = argv[1], op = argv[2];
    const bool smoke = mode == "--bitpoly-smoke" && argc == 6;
    const bool paired = mode == "--bitpoly-cell" && argc == 8 && std::string_view(argv[6]) == "--expected";
    uint64_t degree, seed;
    if ((!paired && !smoke) ||
        (op != "gcd" && op != "extended_gcd") || std::string_view(argv[4]) != "--seed" ||
        !cell_arg_u64(argv[3], &degree) || degree > 1000000 ||
        !cell_arg_u64(argv[5], &seed)) {
        return usage();
    }

    uint64_t state = seed;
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
    const auto ns = std::chrono::duration_cast<std::chrono::nanoseconds>(
        std::chrono::steady_clock::now() - start).count();

    if (extended && s * a + t * b != d) {
        std::fprintf(stderr, "NTL Bézout identity failed at degree %" PRIu64 ", seed %" PRIu64 "\n",
            degree, seed);
        return 1;
    }
    if (smoke) {
        dump(std::cout, a);
        dump(std::cout, b);
        dump(std::cout, d);
        return !std::cout.flush();
    }

    std::ifstream expected(argv[7]);
    if (!expected) {
        std::fprintf(stderr, "could not read gf2 coefficient words from %s\n", argv[7]);
        return 1;
    }
    std::ostringstream actual;
    dump(actual, a);
    dump(actual, b);
    dump(actual, d);
    const std::string words(std::istreambuf_iterator<char>{expected}, {});
    if (actual.str() != words) {
        std::fprintf(stderr, "gf2 and NTL coefficient words differ for %s at degree %" PRIu64
            ", seed %" PRIu64 "\n", argv[2], degree, seed);
        return 1;
    }
    std::printf("ntl,%s,GF(2)[x],0,0,%" PRIu64 ",dense_monic,%" PRIu64 ",%lld,%.12g\n",
        argv[2], degree, seed, static_cast<long long>(ns), 1e9 / ns);
    return std::fflush(stdout) == EOF;
}
