#pragma once
#include <algorithm>
#include <array>
#include "rect_gemm.h"
#include <givaro/modular.h>
#include <givaro/modular-balanced.h>

// Balanced representatives keep signed products below INT64_MAX for large primes.
template<class Callback>
auto with_integer_prime(const ComparisonPrime& prime, Callback callback) {
    if (prime.modulus > INT32_MAX)
        return callback(Givaro::ModularBalanced<int64_t>(prime.modulus));
    return callback(Givaro::Modular<int64_t>(prime.modulus));
}

// FFLAS and LinBox legacy sweeps emit the existing fields in seed-salt order.
inline auto primes_in_legacy_order() {
    std::array<ComparisonPrime, COMPARISON_PRIME_COUNT> fields;
    std::copy_n(comparison_primes, fields.size(), fields.begin());
    std::stable_sort(fields.begin(), fields.end(), [](const auto& a, const auto& b) {
        return a.seed_salt < b.seed_salt;
    });
    return fields;
}
