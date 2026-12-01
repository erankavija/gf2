// Independent full-rank seed selection for the dense uniform matrix contract.
#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <vector>

#if defined(__PCLMUL__) && defined(__x86_64__)
#include <wmmintrin.h>
#endif

#include "dense_cell_args.h"
#include "seed_helpers.h"

template <uint64_t Prime>
struct PrimeField {
    static uint32_t residue(uint64_t draw) { return draw % Prime; }
    static uint32_t multiply(uint32_t a, uint32_t b) { return uint64_t(a) * b % Prime; }
    static uint32_t subtract(uint32_t a, uint32_t b) { return a >= b ? a - b : a + Prime - b; }
    static constexpr uint64_t inverse_exponent = Prime - 2;
};

template <unsigned Degree, uint64_t Polynomial>
struct BinaryField {
    static uint32_t residue(uint64_t draw) { return draw & ((UINT64_C(1) << Degree) - 1); }
    static uint32_t subtract(uint32_t a, uint32_t b) { return a ^ b; }

    static uint32_t multiply(uint32_t a, uint32_t b) {
#if defined(__PCLMUL__) && defined(__x86_64__)
        // Each registered polynomial's tail degree is at most half its
        // degree, so two folds suffice for a product of two residues.
        const auto low = _mm_set_epi64x(0, Polynomial ^ (UINT64_C(1) << Degree));
        const auto mask = _mm_set_epi64x(0, (UINT64_C(1) << Degree) - 1);
        auto product = _mm_clmulepi64_si128(_mm_set_epi64x(0, a), _mm_set_epi64x(0, b), 0);
        for (int fold = 0; fold < 2; ++fold) {
            const auto high = _mm_srli_epi64(product, Degree);
            product = _mm_xor_si128(_mm_and_si128(product, mask), _mm_clmulepi64_si128(high, low, 0));
        }
        return residue(static_cast<uint32_t>(_mm_cvtsi128_si32(product)));
#else
        uint64_t shifted = a;
        uint32_t product = 0;
        for (unsigned bit = 0; bit < Degree; ++bit) {
            product ^= (0u - (b & 1u)) & static_cast<uint32_t>(shifted);
            b >>= 1;
            shifted <<= 1;
            if (shifted >> Degree) shifted ^= Polynomial;
        }
        return product;
#endif
    }
    static constexpr uint64_t inverse_exponent = (UINT64_C(1) << Degree) - 2;
};

template <typename Field>
static uint32_t inverse(uint32_t value) {
    uint32_t result = 1;
    for (uint64_t power = Field::inverse_exponent; power; power >>= 1) {
        if (power & 1) result = Field::multiply(result, value);
        value = Field::multiply(value, value);
    }
    return result;
}

// Every dense reference consumes one draw per entry in logical row-major
// order. FFLAS and LinBox use F.init on the same canonical residue as FLINT
// and NTL zz_p. M4RI and M4RIE use low polynomial-basis bits, as does NTL
// GF2E via little-endian GF2XFromBytes. Native packing is outside this probe.
template <typename Field>
static bool full_rank(size_t n, uint64_t state) {
    std::vector<uint32_t> matrix(n * n);
    for (auto& entry : matrix) entry = Field::residue(gf2_bench_splitmix64(&state));

    for (size_t col = 0; col < n; ++col) {
        auto* pivot = matrix.data() + col * n;
        size_t row = col;
        while (row < n && matrix[row * n + col] == 0) ++row;
        if (row == n) return false;
        if (row != col) std::swap_ranges(pivot + col, pivot + n, matrix.data() + row * n + col);
        const auto scale = inverse<Field>(pivot[col]);
        for (size_t j = col + 1; j < n; ++j) pivot[j] = Field::multiply(pivot[j], scale);
        for (row = col + 1; row < n; ++row) {
            auto* target = matrix.data() + row * n;
            const auto factor = target[col];
            if (!factor) continue;
            for (size_t j = col + 1; j < n; ++j)
                target[j] = Field::subtract(target[j], Field::multiply(factor, pivot[j]));
        }
    }
    return true;
}

static bool full_rank_gf2(size_t n, uint64_t state) {
    const size_t stride = (n + 63) / 64;
    std::vector<uint64_t> matrix(n * stride);
    for (size_t row = 0; row < n; ++row)
        for (size_t col = 0; col < n; ++col)
            matrix[row * stride + col / 64] |= (gf2_bench_splitmix64(&state) & 1) << (col % 64);

    for (size_t col = 0; col < n; ++col) {
        const size_t word = col / 64;
        const uint64_t bit = UINT64_C(1) << (col % 64);
        auto* pivot = matrix.data() + col * stride;
        size_t row = col;
        while (row < n && !(matrix[row * stride + word] & bit)) ++row;
        if (row == n) return false;
        if (row != col)
            std::swap_ranges(pivot + word, pivot + stride, matrix.data() + row * stride + word);
        for (row = col + 1; row < n; ++row) {
            auto* target = matrix.data() + row * stride;
            if (target[word] & bit)
                for (size_t j = word; j < stride; ++j) target[j] ^= pivot[j];
        }
    }
    return true;
}

int main(int argc, char** argv) {
    uint64_t field, seed;
    size_t order;
    const bool binary = argc == 4 && std::strncmp(argv[1], "0x", 2) == 0;
    if (argc != 4 || !dense_cell_seed_parse(argv[1], &field) ||
        !dense_cell_order_parse(argv[2], &order) ||
        !dense_cell_seed_parse(argv[3], &seed)) {
        fprintf(stderr, "usage: dense_seed FIELD_ID N SEED\n");
        return 2;
    }

    bool (*check)(size_t, uint64_t) = nullptr;
    if (!binary) {
#define PRIME(p, criterion, label, salt, shared) if (field == p) check = full_rank<PrimeField<p>>;
#include "comparison-primes.generated.h"
#undef PRIME
    }
    if (!check) switch (field) {
        case 2: check = full_rank_gf2; break;
        case 0x13: check = full_rank<BinaryField<4, 0x13>>; break;
        case 0x11d: check = full_rank<BinaryField<8, 0x11d>>; break;
        case 0x1002d: check = full_rank<BinaryField<16, 0x1002d>>; break;
        case 0x100008299: check = full_rank<BinaryField<32, 0x100008299>>; break;
        default: fprintf(stderr, "unsupported dense seed field\n"); return 2;
    }
    while (!check(order, seed)) ++seed;
    printf("%llu\n", static_cast<unsigned long long>(seed));
}
