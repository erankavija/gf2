// Resident GPU adapter for blcutil 1.1 and 1.1a. See opencl.md.
#define CL_HPP_TARGET_OPENCL_VERSION 120
#define CL_HPP_MINIMUM_OPENCL_VERSION 120
#define CL_HPP_ENABLE_EXCEPTIONS
#include <CL/cl2.hpp>
#include <json/json.h>
#include <openssl/sha.h>

#include <array>
#include <chrono>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <map>
#include <sstream>
#include <stdexcept>
#include <vector>

using Matrix = std::vector<std::array<cl_ulong, 4>>;
using Bins = std::vector<cl_uint>;

static std::string read_file(const std::string& path) {
    std::ifstream input(path, std::ios::binary);
    if (!input) throw std::runtime_error("cannot open " + path);
    return std::string(std::istreambuf_iterator<char>(input), {});
}

static std::string digest(const std::string& bytes) {
    unsigned char hash[SHA256_DIGEST_LENGTH];
    SHA256(reinterpret_cast<const unsigned char*>(bytes.data()), bytes.size(), hash);
    std::ostringstream result;
    for (auto byte : hash)
        result << std::hex << std::setfill('0') << std::setw(2) << static_cast<int>(byte);
    return result.str();
}

static cl::Device gpu(unsigned index) {
    std::vector<cl::Platform> platforms;
    cl::Platform::get(&platforms);
    for (auto& platform : platforms) {
        std::vector<cl::Device> devices;
        platform.getDevices(CL_DEVICE_TYPE_GPU, &devices);
        if (index < devices.size()) return devices[index];
        index -= devices.size();
    }
    throw std::runtime_error("OpenCL GPU unavailable");
}

struct Launch {
    int low, mid, global, local;

    int item_bits(int rank) const {
        if (rank < 1 || rank > 30 || low < 0 || mid < 0 || low > rank || mid > rank ||
            global < 1 || (global & (global - 1)) ||
            local < 0 || (local && global % local))
            throw std::runtime_error("invalid launch geometry");
        int bits = rank - __builtin_ctz(global);
        if (bits < low + mid) throw std::runtime_error("overlapping lookup sections");
        return bits;
    }
};

static Matrix lookup(const Matrix& rows, int offset, int width) {
    Matrix table(1U << width);
    for (unsigned i = 1; i < table.size(); ++i)
        table[i][0] = table[i & (i - 1)][0] ^ rows[offset + __builtin_ctz(i)][0];
    return table;
}

static Bins histogram(cl::Context& context, cl::CommandQueue& queue, cl::Program& program,
                      Launch launch, Matrix& rows, int n) {
    // The benchmark requires systematic rows. The identity minor proves full rank.
    const cl_ulong mask = (cl_ulong(1) << rows.size()) - 1;
    for (size_t i = 0; i < rows.size(); ++i)
        if ((rows[i][0] & mask) != (cl_ulong(1) << i))
            throw std::runtime_error("expected a systematic generator");

    auto upload = [&](Matrix& data) {
        return cl::Buffer(context, CL_MEM_READ_ONLY | CL_MEM_COPY_HOST_PTR,
                          data.size() * sizeof(data[0]), data.data());
    };
    Matrix low = lookup(rows, 0, launch.low);
    Matrix mid = lookup(rows, launch.low, launch.mid);
    auto generator = upload(rows);
    auto lookup0 = upload(low);
    auto lookup1 = upload(mid);
    Bins bins(n + 1);
    size_t size = bins.size() * sizeof(cl_uint);
    cl::Buffer output(context, CL_MEM_READ_WRITE | CL_MEM_COPY_HOST_PTR, size, bins.data());
    cl::Kernel kernel(program, "weightDistribution");
    kernel.setArg(0, output);
    kernel.setArg(1, generator);
    kernel.setArg(2, lookup0);
    kernel.setArg(3, lookup1);
    kernel.setArg(4, launch.item_bits(rows.size()));
    kernel.setArg(5, cl_ulong(0));
    queue.enqueueNDRangeKernel(kernel, cl::NullRange, cl::NDRange(launch.global),
                               launch.local ? cl::NDRange(launch.local) : cl::NullRange);
    queue.enqueueReadBuffer(output, CL_TRUE, 0, size, bins.data());
    return bins;
}

int main(int argc, char **argv) try {
    if (argc != 7) throw std::runtime_error("expected KERNEL GPU LOW MID GLOBAL LOCAL");
    std::string source = read_file(argv[1]);
    const auto sha = digest(source);
    if (sha != "a847733019086bce2dedf2889bf6556fbfc1ad05f44b0c8bf02be7a346201beb")
        throw std::runtime_error("unexpected blcutil kernel digest");
    // All lanes write the same shared counters before the first barrier upstream.
    source.insert(source.find("for (index0", source.find("clear the subtotals")),
                  "if (localId == 0) ");

    const auto device = gpu(std::stoul(argv[2]));
    const Launch launch{std::stoi(argv[3]), std::stoi(argv[4]),
                        std::stoi(argv[5]), std::stoi(argv[6])};
    cl::Context context(device);
    cl::CommandQueue queue(context, device);
    std::map<std::pair<int, int>, cl::Program> programs;
    Json::StreamWriterBuilder writer;
    writer["indentation"] = "";
    Json::Value info;
    info["name"] = "blcutil-opencl";
    info["version"] = "1.1";
    info["threads"] = launch.global;
    info["local"] = launch.local;
    info["low"] = launch.low;
    info["mid"] = launch.mid;
    info["device"] = device.getInfo<CL_DEVICE_NAME>();
    info["driver"] = device.getInfo<CL_DRIVER_VERSION>();
    info["compiler"] = __VERSION__;
    info["source_sha256"] = sha;
    info["kernel_sha256"] = digest(source);
    std::string path = std::filesystem::canonical("/proc/self/exe");
    info["executable"] = path;
    info["sha256"] = digest(read_file(path));
    std::cout << Json::writeString(writer, info) << std::endl;

    std::string line;
    while (std::getline(std::cin, line)) {
        Json::Value request;
        std::istringstream(line) >> request;
        const auto& fixture = request["fixture"];
        const auto& rows = fixture["rows"];
        int n = fixture["n"].asInt(), k = rows.size(), batch = request["batch"].asInt();
        if (fixture["q"].asInt() != 2 || n < k || n > 64 || batch < 1)
            throw std::runtime_error("expected binary code of length at most 64");
        launch.item_bits(k);
        const auto limit = device.getInfo<CL_DEVICE_MAX_CONSTANT_BUFFER_SIZE>();
        if ((size_t(1) << std::max(launch.low, launch.mid)) * sizeof(Matrix::value_type) > limit)
            throw std::runtime_error("lookup exceeds constant buffer capacity");

        auto& program = programs[{n, k}];
        if (!program()) {
            program = cl::Program(context, source);
            std::string flags = "-cl-std=CL1.2 -DCODEPARMN=" + std::to_string(n) +
                " -DCODEPARMK=" + std::to_string(k) +
                " -DLOOKUP0COUNT=" + std::to_string(1 << launch.low) +
                " -DLOOKUP1COUNT=" + std::to_string(1 << launch.mid);
            try {
                program.build({device}, flags.c_str());
            } catch (const cl::Error&) {
                std::cerr << program.getBuildInfo<CL_PROGRAM_BUILD_LOG>(device) << '\n';
                throw;
            }
        }

        Matrix input(k);
        for (int i = 0; i < k; ++i) {
            if (static_cast<int>(rows[i].size()) != n) throw std::runtime_error("row length");
            for (int j = 0; j < n; ++j) {
                unsigned bit = rows[i][j].asUInt();
                if (bit > 1) throw std::runtime_error("nonbinary input");
                input[i][0] |= cl_ulong(bit) << j;
            }
        }
        std::vector<Matrix> inputs(batch, input);
        std::vector<Bins> outputs(batch);
        auto start = std::chrono::steady_clock::now();
        for (int i = 0; i < batch; ++i)
            outputs[i] = histogram(context, queue, program, launch, inputs[i], n);
        auto elapsed = std::chrono::steady_clock::now() - start;

        const auto& expected = fixture["weights"];
        if (expected.size() != outputs[0].size()) throw std::runtime_error("histogram length");
        for (auto& bins : outputs)
            for (int w = 0; w <= n; ++w)
                if (bins[w] != expected[w].asUInt()) throw std::runtime_error("incorrect spectrum");
        Json::Value reply;
        reply["ns"] = Json::Int64(std::chrono::duration_cast<std::chrono::nanoseconds>(elapsed).count());
        for (auto count : outputs[0]) reply["bins"].append(count);
        std::cout << Json::writeString(writer, reply) << std::endl;
    }
    return 0;
} catch (const cl::Error& error) {
    std::cerr << error.what() << " (" << error.err() << ")\n";
    return 1;
} catch (const std::exception& error) {
    std::cerr << error.what() << '\n';
    return 1;
}
