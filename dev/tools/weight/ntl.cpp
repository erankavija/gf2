#include <NTL/BasicThreadPool.h>
#include <NTL/ZZX.h>
#include <NTL/version.h>

#include <chrono>
#include <exception>
#include <iostream>
#include <limits>
#include <sstream>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

using NTL::ZZ;
using NTL::ZZX;

namespace {

const ZZX& factor_power(std::vector<ZZX>& powers, std::size_t exponent) {
    auto& power = powers[exponent];
    if (NTL::IsZero(power)) {
        NTL::sqr(power, factor_power(powers, exponent / 2));
        if (exponent % 2 != 0) {
            NTL::mul(power, power, powers[1]);
        }
    }
    return power;
}

ZZX substitute(const ZZ* counts, std::size_t size, std::vector<ZZX>& positive,
               std::vector<ZZX>& negative) {
    if (size == 1) {
        return ZZX(0, counts[0]);
    }

    // Splitting the coefficient interval by weight factors out opposite
    // powers of the two linear forms from its two halves.
    const std::size_t lower = size / 2;
    const std::size_t upper = size - lower;
    auto left = substitute(counts, lower, positive, negative);
    auto right = substitute(counts + lower, upper, positive, negative);
    if (!NTL::IsZero(left)) {
        NTL::mul(left, left, factor_power(positive, upper));
    }
    if (!NTL::IsZero(right)) {
        NTL::mul(right, right, factor_power(negative, lower));
    }
    NTL::add(left, left, right);
    return left;
}

std::vector<ZZ> transform(long order, const std::vector<ZZ>& counts) {
    ZZ total;
    for (const auto& count : counts) {
        total += count;
    }
    if (NTL::IsZero(total)) {
        throw std::invalid_argument("the histogram total must be positive");
    }

    std::vector<ZZX> positive(counts.size() / 2 + 2), negative(positive.size());
    NTL::SetCoeff(positive[1], 0, 1);
    NTL::SetCoeff(positive[1], 1, order - 1);
    NTL::SetCoeff(negative[1], 0, 1);
    NTL::SetCoeff(negative[1], 1, -1);
    const auto numerator = substitute(counts.data(), counts.size(), positive, negative);

    std::vector<ZZ> bins(counts.size());
    for (std::size_t weight = 0; weight < bins.size(); ++weight) {
        const auto& coefficient = NTL::coeff(numerator, static_cast<long>(weight));
        if (coefficient < 0 || !NTL::divide(bins[weight], coefficient, total)) {
            throw std::invalid_argument("dual coefficients must be nonnegative integers");
        }
    }
    return bins;
}

void process(const std::string& line) {
    std::istringstream input(line);
    long batch, order, length;
    if (!(input >> batch >> order >> length) || batch < 1 || order < 2 ||
        length < 0 || length == std::numeric_limits<long>::max()) {
        throw std::invalid_argument("invalid batch, field order, or code length");
    }
    std::vector<ZZ> counts(length + 1);
    for (auto& count : counts) {
        if (!(input >> count) || count < 0) {
            throw std::invalid_argument("expected a nonnegative integer for each weight");
        }
    }
    std::string extra;
    if (input >> extra) {
        throw std::invalid_argument("unexpected data after the histogram");
    }

    using Clock = std::chrono::steady_clock;
    Clock::duration elapsed{};
    std::vector<ZZ> expected;
    for (long repetition = 0; repetition < batch; ++repetition) {
        const auto fresh = counts;
        const auto start = Clock::now();
        auto bins = transform(order, fresh);
        elapsed += Clock::now() - start;
        if (repetition == 0) {
            expected = std::move(bins);
        } else if (bins != expected) {
            throw std::runtime_error("MacWilliams transform changed between repetitions");
        }
    }
    std::cout << "{\"ns\":" << std::chrono::duration_cast<std::chrono::nanoseconds>(elapsed).count()
              << ",\"bins\":[";
    const char* separator = "";
    for (const auto& bin : expected) {
        std::cout << separator << bin;
        separator = ",";
    }
    std::cout << "]}" << std::endl;
}

}  // namespace

int main(int argc, char** argv) {
    try {
        if (argc != 3 || std::string(argv[1]) != "ntl") {
            throw std::invalid_argument("usage: ntl ntl THREADS");
        }
        const std::string thread_argument = argv[2];
        std::size_t end;
        const long threads = std::stol(thread_argument, &end);
        if (threads < 1 || end != thread_argument.size()) {
            throw std::invalid_argument("expected a positive thread count");
        }
        NTL::SetNumThreads(threads);
        if (NTL::AvailableThreads() != threads) {
            throw std::invalid_argument("requested thread count is unavailable in this NTL build");
        }

        std::cout << "NTL " << NTL_VERSION << std::endl;
        for (std::string line; std::getline(std::cin, line);) {
            process(line);
        }
    } catch (const std::exception& error) {
        std::cerr << "ntl: " << error.what() << '\n';
        return 1;
    }
}
