# julia --project=PROJECT --threads N codingtheory.jl weights [TRIALS] [native|fq]
# julia --project=PROJECT --threads N codingtheory.jl dual
# TRIALS selects the trellis permutation trial count, including zero.
# Prime fields use Nemo.Native.GF by default. Choose fq for the general GF.
# PROJECT provides CodingTheory and JSON3. Each input line contains the
# fixture and batch size supplied by campaign.py. After the identity line,
# each response carries elapsed nanoseconds for the batch and the full bins.
# Package startup can emit a carriage return before the first JSON line.
redirect_stdout(stderr) do
    @eval import CodingTheory as CT
end
import JSON3, Random, SHA

# Untyped JSON3 parsing converts counts beyond Int64 to floating point.
const Fixture = @NamedTuple{q::Int, n::Int, seed::Int, rows::Vector{Vector{Int}},
                            weights::Vector{Int128}, dual::Vector{Int128}}
const Request = @NamedTuple{fixture::Fixture, batch::Int}

function generator(f, native)
    F = native && f.q in (2, 3, 5) ? CT.Oscar.Nemo.Native.GF(f.q) : CT.GF(f.q)
    p = Int(CT.characteristic(F))
    a = if f.q == 4
        first(x for x in F if x^2 == x + 1)
    elseif f.q == 9
        first(x for x in F if x^2 == F(2))
    else
        zero(F)
    end
    symbols = [F(i % p) + (i ÷ p) * a for i in 0:f.q-1]
    CT.matrix(F, [symbols[row[j] + 1] for row in f.rows, j in 1:f.n])
end

function dense(counts, n)
    bins = zeros(BigInt, n + 1)
    for (w, count) in counts
        bins[w + 1] = count
    end
    bins
end

function weights(matrix, trials)
    code = CT.LinearCode(matrix)
    haskey(code.cache, :weight_dist) && error("cached weight distribution")
    isnothing(trials) && return CT.weight_distribution_array(code)
    dense(CT.weight_distribution_trellis(code; num_trials=trials), code.n)
end

function dual(histogram, q)
    m = sum(histogram)
    k = 0
    while m > 1
        m, rem = divrem(m, q)
        iszero(rem) || error("code size is not a power of q")
        k += 1
    end
    n = length(histogram) - 1
    sparse = Dict(i-1 => x for (i, x) in enumerate(histogram) if !iszero(x))
    dense(CT.MacWilliams_HWE_transform(sparse, n, k, q), n)
end

function measure(operation, inputs, expected)
    start = time_ns()
    answers = map(operation, inputs)
    ns = time_ns() - start
    length(IdSet{eltype(answers)}(answers)) == length(inputs) || error("cached answer")
    all(==(expected), answers) || error("weight histogram mismatch")
    (; ns, bins=first(answers))
end

function execute(request, mode, trials, native)
    f, batch = request
    batch > 0 || error("batch must be positive")
    if mode == "weights"
        matrix = generator(f, native)
        inputs = [deepcopy(matrix) for _ in 1:batch]
        Random.seed!(f.seed)
        measure(m -> weights(m, trials), inputs, f.weights)
    else
        inputs = [BigInt.(f.weights) for _ in 1:batch]
        measure(h -> dual(h, f.q), inputs, f.dual)
    end
end

function emit(data)
    println(JSON3.write(data))
    flush(stdout)
end

function options(args)
    mode = first(args)
    mode in ("weights", "dual") || error("expected weights or dual")
    rest = args[2:end]
    mode == "dual" && !isempty(rest) && error("unexpected argument")
    carrier = !isempty(rest) && last(rest) in ("native", "fq") ? pop!(rest) : "native"
    length(rest) <= 1 || error("unexpected argument")
    trials = isempty(rest) ? nothing : parse(Int, only(rest))
    !isnothing(trials) && trials < 0 && error("negative permutation trials")
    (mode, trials, carrier == "native")
end

function main()
    screening = ARGS == ["screen"]
    config = screening ? nothing : options(ARGS)
    executable = realpath(first(Base.julia_cmd().exec))
    version = (; julia=string(VERSION), CodingTheory=string(pkgversion(CT)),
               JSON3=string(pkgversion(JSON3)))
    emit((; name="CodingTheory.jl", version, threads=Threads.nthreads(), executable,
          sha256=bytes2hex(open(SHA.sha256, executable))))
    for line in eachline(stdin)
        if screening && startswith(line, "[")
            config = options(JSON3.read(line, Vector{String}))
            continue
        end
        isnothing(config) && error("missing screen options")
        emit(execute(JSON3.read(line, Request), config...))
    end
end

if abspath(PROGRAM_FILE) == @__FILE__
    main()
end
