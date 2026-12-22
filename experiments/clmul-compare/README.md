# Carry-less product comparison

Throughput of gf2's long carry-less polynomial product against gf2x
(`@/citation/GfTwoX2026`) on identical seeded operands (@/issue/befccab3).
[`compare.sh`](compare.sh) times gf2's production long product,
`gf2_core::gf2m::wide::clmul_slice_overwrite` with the `simd` feature, and gf2x's
`gf2x_mul_r` with a reentrant pool, at the operand lengths
[`src/lib.rs`](src/lib.rs) lists, on one core. Each size checks that the two
products agree word for word before timing, and a rate is the median of the
samples `src/lib.rs` states.

The comparison binary is the [`external/`](external/) crate, outside the
workspace: its build links the gf2x install prefix `GF2_GF2X_PREFIX` names.
Run [`stage-references.sh`](stage-references.sh) on the measurement host with
`GF2_EXT_ROOT` set to the external staging root. The script pins the source
and build options and installs the gf2x profiles under
`$GF2_EXT_ROOT/c7113c5a`. Set `GF2_GF2X_ROOT` to that directory.
`compare.sh` builds the comparison binary once per `prefix-*` directory
and reports gf2x's fastest configuration per size. The staging script
reuses existing prefixes.

Run `bash experiments/clmul-compare/compare.sh` for an indication and add
`--window` for a stated result, which needs a quiet host the caller
arranges. Both modes write the labelled table under `target/`, below
the host and the SHA-256 of each measured binary and of the gf2x library it
loads.
