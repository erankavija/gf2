# benchmarks/reference/Makefile
#
# Builds the reference benchmark binaries inside the container.
# Assumes fflas-ffpack, givaro, m4ri, ntl, and flint are installed
# under /usr/local/ (the Containerfile arranges this).
#
# Recipes are silenced (`@`-prefixed) so `make -B` does NOT echo the
# compile command to stdout. Earlier versions echoed each compile
# line; run.sh's COMPILE_CMD redirects stdout into the run's CSV
# file, so an echoed compile line corrupts the CSV with non-data
# content that breaks `analyze.py` parsing. Echoing the command to
# **stderr** would also work (since run.sh only redirects stdout to
# the CSV), but `@`-prefix is the conventional Make idiom and keeps
# the harness self-documenting via run.sh's own status output.

CXX      ?= g++
CC       ?= gcc
CXXSTD   ?= -std=c++17
CSTD     ?= -std=c11
OPT      ?= -O3 -march=native

# pkg-config drives include + link flags for fflas/givaro.
FFLAS_CFLAGS := $(shell pkg-config --cflags fflas-ffpack givaro)
FFLAS_LIBS   := $(shell pkg-config --libs   fflas-ffpack givaro)
# The BLAS the drivers link; the image sets it to its FFLAS_BLAS_LIBS.
BLAS_LIBS ?= -lopenblas

# M4RI is a plain Autoconf install: header at /usr/local/include/m4ri,
# library at /usr/local/lib/libm4ri.so.
M4RI_CFLAGS := -I/usr/local/include
M4RI_LIBS   := -L/usr/local/lib -lm4ri -lm

# LinBox pkg-config supplies its transitive FFLAS, Givaro and OpenBLAS dependencies.
LINBOX_CFLAGS := $(shell pkg-config --cflags linbox 2>/dev/null || echo "-I/usr/local/include")
LINBOX_LIBS   := $(shell pkg-config --libs   linbox 2>/dev/null || echo "-L/usr/local/lib -llinbox")

# M4RIE installs alongside M4RI under /usr/local; it depends on M4RI
# transitively. Header at /usr/local/include/m4rie/, library at
# /usr/local/lib/libm4rie.so.
M4RIE_CFLAGS := -I/usr/local/include
M4RIE_LIBS   := -L/usr/local/lib -lm4rie -lm4ri -lm

# NTL: header at /usr/local/include/NTL, library at /usr/local/lib/libntl.so.
# Both NTL builds use NTL_GMP_LIP=on and depend on GMP at runtime.
NTL_CFLAGS := -I/usr/local/include
NTL_LIBS   := -L/usr/local/lib -lntl -lgmp -lm

# ntl_bitpoly_bench links the NTL install under NTL_BITPOLY_PREFIX. A
# nonempty NTL_BITPOLY_GF2X names the gf2x library directory the executable
# loads first, which also serves libntl's own gf2x dependency.
NTL_BITPOLY_PREFIX ?= /opt/ntl-gf2x
NTL_BITPOLY_GF2X   ?=
NTL_BITPOLY_CFLAGS := -I$(NTL_BITPOLY_PREFIX)/include
NTL_BITPOLY_GF2X_LIBS := -Wl,--no-as-needed -L$(NTL_BITPOLY_GF2X) -lgf2x -Wl,-rpath,$(NTL_BITPOLY_GF2X)
NTL_BITPOLY_LIBS   := $(if $(NTL_BITPOLY_GF2X),$(NTL_BITPOLY_GF2X_LIBS)) \
	$(NTL_BITPOLY_PREFIX)/lib/libntl.so -Wl,-rpath,$(NTL_BITPOLY_PREFIX)/lib -lgmp -lm

# FLINT: header at /usr/local/include/flint, library at /usr/local/lib/libflint.so.
# FLINT depends on GMP and MPFR.
FLINT_CFLAGS := -I/usr/local/include
FLINT_LIBS   := -L/usr/local/lib -lflint -lmpfr -lgmp -lm

.PHONY: all clean
all: dense_seed fflas_bench m4ri_bench linbox_bench m4rie_bench ntl_bench flint_bench ntl_flint_smoke charpoly_minpoly_smoke ntl_gf2pow32_smoke fflas_sparse_bench linbox_sparse_bench linbox_sparse_rref sparse_smoke

comparison-primes.generated.h: comparison-primes.inc
	@tmp=$$(mktemp "$@.XXXXXX") && \
	  sed -n -e '/^[[:space:]]*(/ { s/^[[:space:]]*(/PRIME(/; s/),[[:space:]]*$$/)/; s/"shared")$$/1)/; s/"fflas")$$/0)/; p; }' $< > "$$tmp" && mv "$$tmp" "$@"

fflas_bench: fflas_bench.cpp comparison_givaro.h rect_gemm.h comparison-primes.generated.h dense_cell_args.h cell_args.h
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(FFLAS_CFLAGS) $< $(FFLAS_LIBS) $(BLAS_LIBS) -o $@

# fflas-ffpack sparse SpMV / SpMM harness (jit:47698404). Same link line
# as `fflas_bench` since both pull in fflas-ffpack + givaro + openblas.
fflas_sparse_bench: fflas_sparse_bench.cpp
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(FFLAS_CFLAGS) $< $(FFLAS_LIBS) $(BLAS_LIBS) -o $@

# LinBox sparse harness (jit:47698404) — sparse-elim canonical, SpMV
# cross-check. Uses the same link line as `linbox_bench`.
linbox_sparse_bench: linbox_sparse_bench.cpp
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(LINBOX_CFLAGS) $(FFLAS_CFLAGS) $< $(LINBOX_LIBS) $(FFLAS_LIBS) $(BLAS_LIBS) -o $@

linbox_sparse_rref: linbox_sparse_rref.cpp
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(LINBOX_CFLAGS) $(FFLAS_CFLAGS) $< $(LINBOX_LIBS) $(FFLAS_LIBS) $(BLAS_LIBS) -o $@

# Cross-equality oracle for sparse cells at n=16 (jit:47698404; the comparable-semantics requirement of issue 1d6043e8).
# Links LinBox in addition to fflas-ffpack so the smoke chain has two
# independent witnesses for the cells the design names: jit:0f708b36
# added `linbox_oracle_spmv` (GF(2) spmv cross-check); jit:0d6ca3b6 added
# `oracle_sparse_elim` using `GaussDomain::NoReordering` as the second-
# library witness for sparse-elim cells. `-fopenmp` is required because
# LinBox's GaussDomain uses OpenMP-parallelised inner loops on this host.
#
# Runtime dependency (jit:96fde7c7): the binary loads
# `/reference-benchmarks/sparse_smoke_n16.bin` at startup and asserts
# byte-equality between the candidate output and the gf2-core
# ground-truth recorded there. The ground-truth file is regenerated
# on every `benchmarks/smoke.sh` run via the emitter's repository-root
# default:
#   cargo run --release -p gf2-coding \
#     --example sparse_smoke_emit_expected --features bench-csv
# The path can be overridden via `--expected PATH` or the
# `GF2_SPARSE_SMOKE_EXPECTED` env var. Use `./sparse_smoke --self-test`
# to verify the file structure parses without running candidates.
sparse_smoke: sparse_smoke.cpp
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(LINBOX_CFLAGS) $(FFLAS_CFLAGS) $< $(LINBOX_LIBS) $(FFLAS_LIBS) $(BLAS_LIBS) -o $@

m4ri_bench: m4ri_bench.c rect_gemm.h comparison-primes.generated.h dense_cell_args.h cell_args.h
	@$(CC) $(CSTD) $(OPT) $(M4RI_CFLAGS) $< $(M4RI_LIBS) -o $@

ntl_bench: ntl_bench.cpp gf2pow32_constants.h rect_gemm.h comparison-primes.generated.h dense_cell_args.h cell_args.h
	@$(CXX) $(CXXSTD) $(OPT) $(NTL_CFLAGS) $< $(NTL_LIBS) -o $@

# Opt-in target; run.sh builds it once per NTL configuration.
ntl_bitpoly_bench: ntl_bitpoly_bench.cpp seed_helpers.h cell_args.h
	@$(CXX) $(CXXSTD) $(OPT) $(NTL_BITPOLY_CFLAGS) $< $(NTL_BITPOLY_LIBS) -o $@

flint_bench: flint_bench.c rect_gemm.h comparison-primes.generated.h dense_cell_args.h cell_args.h
	@$(CC) $(CSTD) $(OPT) $(FLINT_CFLAGS) $< $(FLINT_LIBS) -o $@

# Cross-equality oracle exercising the comparable-semantics requirement contracts at n=16
# for every cell that BOTH NTL and FLINT cover, plus FLINT-only invariants
# for pluq/echelon/minpoly. Linked against both libraries.
ntl_flint_smoke: ntl_flint_smoke.cpp
	@$(CXX) $(CXXSTD) $(OPT) $(NTL_CFLAGS) $(FLINT_CFLAGS) $< \
	  $(NTL_LIBS) $(FLINT_LIBS) -o $@

# GF(2^32) bitwise-equality oracle (jit:b13799ac, R2 rewrite). Direct
# gf2-core ↔ NTL byte-equality check at n=16: loads the ground-truth
# file `/reference-benchmarks/gf2pow32_smoke_n16.bin` emitted by the
# Cargo example `gf2pow32_smoke_emit_expected` and asserts byte-equality
# between NTL `mat_GF2E::mul` output and the gf2-core ground-truth.
# Linked against NTL only.
ntl_gf2pow32_smoke: ntl_gf2pow32_smoke.cpp gf2pow32_constants.h
	@$(CXX) $(CXXSTD) $(OPT) $(NTL_CFLAGS) $< $(NTL_LIBS) -o $@

linbox_bench: linbox_bench.cpp comparison_givaro.h rect_gemm.h comparison-primes.generated.h dense_cell_args.h cell_args.h
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(LINBOX_CFLAGS) $(FFLAS_CFLAGS) $< $(LINBOX_LIBS) $(FFLAS_LIBS) $(BLAS_LIBS) -o $@

m4rie_bench: m4rie_bench.c m4rie_map.h rect_gemm.h comparison-primes.generated.h dense_cell_args.h cell_args.h
	@$(CC) $(CSTD) $(OPT) $(M4RIE_CFLAGS) $< $(M4RIE_LIBS) -o $@

# Single-cell driver used to capture perf-stat for the m4rie promotion
# evidence (jit:507b0036). Pinned to matmul × GF(2^16) × n=1024, uniform.
m4rie_one_cell: m4rie_one_cell.c
	@$(CC) $(CSTD) $(OPT) $(M4RIE_CFLAGS) $< $(M4RIE_LIBS) -o $@

# Cross-library characteristic-polynomial equality for LinBox and FLINT.
charpoly_minpoly_smoke: charpoly_minpoly_smoke.cpp
	@$(CXX) $(CXXSTD) $(OPT) -fopenmp $(LINBOX_CFLAGS) $(FFLAS_CFLAGS) $(FLINT_CFLAGS) $< \
	  $(LINBOX_LIBS) $(FFLAS_LIBS) $(FLINT_LIBS) $(BLAS_LIBS) -o $@

clean:
	rm -f comparison-primes.generated.h dense_seed fflas_bench m4ri_bench linbox_bench m4rie_bench m4rie_one_cell ntl_bench ntl_bitpoly_bench flint_bench ntl_flint_smoke charpoly_minpoly_smoke ntl_gf2pow32_smoke fflas_sparse_bench linbox_sparse_bench linbox_sparse_rref sparse_smoke

dense_seed: dense_seed.cpp comparison-primes.generated.h dense_cell_args.h cell_args.h seed_helpers.h
	@$(CXX) $(CXXSTD) $(OPT) $< -o $@
