using Test
include("codingtheory.jl")

@test options(["dual"]) == ("dual", nothing, true)
for (suffix, native) in [([], true), (["native"], true), (["fq"], false)]
    @test options(["weights", suffix...]) == ("weights", nothing, native)
    @test options(["weights", "0", suffix...]) == ("weights", 0, native)
end
@test_throws ErrorException options(["dual", "fq"])
@test_throws ErrorException options(["weights", "-1", "fq"])
