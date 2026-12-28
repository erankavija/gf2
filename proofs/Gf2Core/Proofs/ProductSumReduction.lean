/-
  Gf2Core.Proofs.ProductSumReduction — the prime-field product-sum reductions
  behind the extension-field product routes (@/issue/b2bbf595), following the
  proof sketch `.jit/docs/47c1538f-gfpn-sota-gaps/proof-sketch.md` of
  @/issue/f64e7f9c: the one-REDC reduction `Fp::reduce_product_sum_wide` (L-P1)
  and the block kernel's per-cell reduction (L-P2).

  Binding mode: L-P1 binds by direct extraction; its theorems are about
  `gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide`
  in `Gf2Core/Funs.lean`. L-P2 is a ℕ-level model of `reduce_sum`,
  `below_p_r` and `block_chunked` in `crates/gf2-core/src/gfp/block_gemm.rs`,
  which `cfg(verify_lean)` compiles out, over any REDC meeting `RedcSpec`;
  `extractedRedc_spec` discharges `RedcSpec` for the extracted `redc`. Each
  lemma names its refinement anchor in the test modules of
  `crates/gf2-core/src/gfp/mod.rs` and `crates/gf2-core/src/gfp/block_gemm.rs`.

  Axiom footprint: this module declares no axiom and contains no `sorry`.
  `reduceSum_spec` and `hl_split` rest on `propext`, `Classical.choice` and
  `Quot.sound` alone. The theorems over extracted code add what they inherit:
  the `native_decide` auxiliary axioms of `Gf2Core.Proofs.Progress` and
  `Gf2Core.Proofs.MontgomeryRoundtrip` through `redc_value_spec`, and, for the
  statements that mention `gfp.use_specialized_storage`, the uninterpreted
  extraction constant `core.num.U64.trailing_zeros` of
  `Gf2Core/FunsExternal.lean`.
-/
import Aeneas
import Gf2Core.Proofs.ResultSpec
import Gf2Core.Proofs.MontgomeryRoundtrip
import Gf2Core.Proofs.ModArith
import Mathlib.Data.ZMod.Basic

open Aeneas Aeneas.Std Result Aeneas.Std.WP
open gf2_core

set_option maxHeartbeats 1600000

noncomputable section

namespace ProductSumReduction

/-! ## L-P2 — block-kernel per-cell reduction -/

/-- `below_p_r`: the high word replaced by its residue modulo `P`. -/
def belowPR (P t : ℕ) : ℕ := (t / 2^64 % P) * 2^64 + t % 2^64

/-- `reduce_sum`: `REDC(β(L)) + REDC(REDC(β(H)) · (R² mod P))`, one conditional
subtraction. -/
def reduceSum (ρ : ℕ → ℕ) (P H L : ℕ) : ℕ :=
  let s := ρ (belowPR P L) + ρ (ρ (belowPR P H) * (2^128 % P))
  if P ≤ s then s - P else s

/-- REDC's specification, discharged for the extracted `redc` by
`redc_value_spec` in `extractedRedc_spec`. -/
def RedcSpec (ρ : ℕ → ℕ) (P : ℕ) : Prop :=
  ∀ t < P * 2^64, ρ t < P ∧ ρ t * 2^64 ≡ t [MOD P]

theorem belowPR_lt {P : ℕ} (hP : 0 < P) (t : ℕ) : belowPR P t < P * 2^64 := by
  unfold belowPR
  have h1 : t / 2^64 % P + 1 ≤ P := Nat.mod_lt _ hP
  have h2 : t % 2^64 < 2^64 := Nat.mod_lt _ (by norm_num)
  nlinarith

theorem belowPR_modEq (P t : ℕ) : belowPR P t ≡ t [MOD P] := by
  unfold belowPR
  conv_rhs => rw [← Nat.div_add_mod' t (2^64)]
  exact Nat.ModEq.add_right _ (Nat.ModEq.mul_right _ (Nat.mod_modEq _ _))

/-- **L-P2.** `reduce_sum` lands below `P` and is congruent to `(H·2^64 + L)·R⁻¹`:
the per-cell result of the block kernel is the Montgomery image of the cell's
full-width sum. No inverse of `R` is used.

Production path: `reduce_sum` and `below_p_r` in `gf2_core::gfp::block_gemm`
(`crates/gf2-core/src/gfp/block_gemm.rs`), reached through
`Fp::try_simd_gemm_classical`.

Refinement anchors: `reduction_matches_modular_arithmetic_for_full_width_sums`,
`kernel_matches_scalar_route_at_word_boundaries` and
`kernel_matches_scalar_route_at_the_accumulator_bound` with their `_p32`,
`_p48` and `_p63` variants, in the test module of
`crates/gf2-core/src/gfp/block_gemm.rs`. -/
theorem reduceSum_spec {ρ : ℕ → ℕ} {P : ℕ} (hP : 2 < P) (hP63 : P < 2^63) (hρ : RedcSpec ρ P)
    (H L : ℕ) :
    reduceSum ρ P H L < P ∧ reduceSum ρ P H L * 2^64 ≡ H * 2^64 + L [MOD P] := by
  have hP0 : 0 < P := by omega
  obtain ⟨hlam, hlamm⟩ := hρ _ (belowPR_lt hP0 L)
  obtain ⟨hH, hHm⟩ := hρ _ (belowPR_lt hP0 H)
  have hin : ρ (belowPR P H) * (2^128 % P) < P * 2^64 := by
    have : 2^128 % P < P := Nat.mod_lt _ hP0
    calc ρ (belowPR P H) * (2^128 % P) < P * P := Nat.mul_lt_mul'' hH this
      _ ≤ P * 2^64 := Nat.mul_le_mul_left _ (by omega)
  obtain ⟨hη, hηm⟩ := hρ _ hin
  set lam := ρ (belowPR P L)
  set η := ρ (ρ (belowPR P H) * (2^128 % P))
  have hsum : (lam + η) * 2^64 ≡ H * 2^64 + L [MOD P] := by
    rw [← ZMod.natCast_eq_natCast_iff] at *
    have hL := belowPR_modEq P L
    have hH' := belowPR_modEq P H
    rw [← ZMod.natCast_eq_natCast_iff] at hL hH'
    have h128 : ((2^128 % P : ℕ) : ZMod P) = (2^64 : ZMod P) * 2^64 := by
      rw [ZMod.natCast_mod]; push_cast; ring
    push_cast at hlamm hHm hηm hL hH' h128 ⊢
    rw [h128] at hηm
    rw [add_mul, hlamm, hL, hηm]
    linear_combination (2^64 : ZMod P) * hHm + (2 ^ 64 : ZMod P) * hH'
  unfold reduceSum
  simp only
  split_ifs with hs
  · refine ⟨by omega, ?_⟩
    have : (lam + η - P) * 2^64 + P * 2^64 = (lam + η) * 2^64 := by
      rw [← Nat.add_mul, Nat.sub_add_cancel hs]
    refine Nat.ModEq.trans ?_ hsum
    unfold Nat.ModEq
    rw [← this, Nat.add_mul_mod_self_left]
  · exact ⟨by omega, hsum⟩

/-- **L-P2 (the H/L split).** The split of the chunk accumulators into high and
low words loses nothing: over ℕ they recombine exactly.

Production path: `block_chunked` in `gf2_core::gfp::block_gemm`
(`crates/gf2-core/src/gfp/block_gemm.rs`), which adds each chunk's high word
to `H` and its low word to `L`; that neither sum wraps is register row A-05.

Refinement anchors: `chunk_length_is_the_delayed_reduction_bound` and
`kernel_matches_scalar_route_at_the_accumulator_bound` with its variants, in the
test module of `crates/gf2-core/src/gfp/block_gemm.rs`. -/
theorem hl_split {c : ℕ} (acc : Fin c → ℕ) :
    (∑ i, acc i / 2^64) * 2^64 + ∑ i, acc i % 2^64 = ∑ i, acc i := by
  rw [Finset.sum_mul, ← Finset.sum_add_distrib]
  exact Finset.sum_congr rfl fun i _ => Nat.div_add_mod' _ _

/-! ## L-P1 — the extracted one-REDC product-sum reduction -/

/-- **L-P1 (direct extraction).** In Montgomery storage, the extracted
`reduce_product_sum_wide` returns a word below `P` whose product with
`R = 2^64` is congruent to the wide sum: one REDC of the wide value with its
high word replaced by its residue.

Production path: `Fp::reduce_product_sum_wide` in
`crates/gf2-core/src/gfp/mod.rs`, extracted as
`gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide`.
The statement is about the extracted body itself; the tests below decide the
same claim on the compiled code:
`test_storage_domain_product_sum_matches_canonical_dot`,
`test_montgomery_product_sum_reduction_bounds` and
`test_montgomery_dot_product_chunk_boundaries` in the test module of
`crates/gf2-core/src/gfp/mod.rs`. -/
theorem reduce_product_sum_wide_spec {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hmont : gfp.use_specialized_storage P = ok false) (wide : Std.U128) :
    ∃ z, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide P d wide
      = ok z ∧ z.1.val < P.val ∧ z.1.val * 2 ^ 64 % P.val = wide.val % P.val := by
  have hP0 : 0 < P.val := by have := hP.2.1; omega
  have hP63 : P.val ≤ 2 ^ 63 := hP.2.2
  have hne : P ≠ 2#u64 := by
    intro h; apply hP2; rw [h]; rfl
  apply result_spec_exists
  unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide
  simp only [hne, hmont, bind_ok, ite_false, Bool.false_eq_true]
  have hw : wide.val < 2 ^ 128 := wide.hBounds
  step as ⟨i, hi, _⟩
  have hi_val : i.val = wide.val / 2 ^ 64 := by
    rw [hi]; simp [Nat.shiftRight_eq_div_pow]
  step as ⟨i1, hi1⟩
  have hi1_val : i1.val = wide.val / 2 ^ 64 := by
    rw [hi1, UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i (by
      have : UScalarTy.U64.numBits = 64 := by decide
      rw [this, hi_val]; omega), hi_val]
  step as ⟨high, hhigh⟩
  have hhigh_lt : high.val < P.val := by rw [hhigh]; exact Nat.mod_lt _ hP0
  step as ⟨i2, hi2⟩
  have hi2_val : i2.val = high.val := by rw [hi2]; exact U64.cast_U128_val_eq high
  step as ⟨i3, hi3, _⟩
  have hi3_val : i3.val = high.val * 2 ^ 64 := by
    have hsize : U128.size = 2 ^ 128 := by simp [U128.size, U128.numBits]
    rw [hi3, hi2_val, Nat.shiftLeft_eq, hsize]
    apply Nat.mod_eq_of_lt
    calc high.val * 2 ^ 64 < 2 ^ 63 * 2 ^ 64 :=
          Nat.mul_lt_mul_of_pos_right (by omega) (by norm_num)
      _ ≤ 2 ^ 128 := by norm_num
  step as ⟨i4, hi4⟩
  have hi4_val : i4.val = wide.val % 2 ^ 64 := by rw [hi4]; exact UScalar.cast_val_eq .U64 wide
  step as ⟨i5, hi5⟩
  have hi5_val : i5.val = wide.val % 2 ^ 64 := by
    rw [hi5, U64.cast_U128_val_eq, hi4_val]
  step as ⟨i6, hi6, _⟩
  have hi6_val : i6.val = high.val * 2 ^ 64 + wide.val % 2 ^ 64 := by
    rw [hi6, UScalar.val_or, hi3_val, hi5_val, ← Nat.shiftLeft_eq]
    exact (Nat.shiftLeft_add_eq_or_of_lt (Nat.mod_lt _ (by norm_num)) _).symm
  have hi6_lt : i6.val < P.val * 2 ^ 64 := by
    rw [hi6_val]
    have : wide.val % 2 ^ 64 < 2 ^ 64 := Nat.mod_lt _ (by norm_num)
    nlinarith
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := MontRoundtrip.redc_value_spec hP hP2 hi6_lt
  rw [hr_eq, bind_ok]
  refine (spec_ok _).mpr ⟨hr_lt, ?_⟩
  show r.val * 2 ^ 64 % P.val = wide.val % P.val
  rw [hr_val, hi6_val, hhigh, hi1_val]
  have := ProductSumReduction.belowPR_modEq P.val wide.val
  exact this

/-- **L-P1 (canonical branch).** For `P = 2` and for specialized storage the
extracted `reduce_product_sum_wide` is the residue `wide mod P`. Its link to
`gfp.Fp.value` under specialized storage is gap G-05 of the sketch.

Refinement anchors: those of `reduce_product_sum_wide_spec`. -/
theorem reduce_product_sum_wide_canonical {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) (hP : ValidPrime P)
    (hcanon : P.val = 2 ∨ gfp.use_specialized_storage P = ok true) (wide : Std.U128) :
    ∃ z, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide P d wide
      = ok z ∧ z.1.val = wide.val % P.val := by
  have hP0 : 0 < P.val := by have := hP.2.1; omega
  have hP64 : P.val ≤ 2 ^ 63 := hP.2.2
  apply result_spec_exists
  unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide
  have hspec : ¬P = 2#u64 → gfp.use_specialized_storage P = ok true := by
    intro h2
    rcases hcanon with h | h
    · exact absurd (by apply UScalar.eq_of_val_eq; rw [h]; rfl) h2
    · exact h
  by_cases h2 : P = 2#u64
  all_goals
    first
      | rw [if_pos h2]
      | rw [if_neg h2, hspec h2, bind_ok, if_pos rfl]
    step as ⟨i, hi⟩
    have hi_val : i.val = P.val := by rw [hi]; exact U64.cast_U128_val_eq P
    step as ⟨i1, hi1⟩
    step as ⟨i2, hi2⟩
    have hi1_val : i1.val = wide.val % P.val := by rw [hi1, hi_val]
    refine (spec_ok _).mpr ?_
    show i2.val = wide.val % P.val
    rw [hi2, UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i1 (by
      have : UScalarTy.U64.numBits = 64 := by decide
      rw [this, hi1_val]
      have := Nat.mod_lt wide.val hP0
      omega), hi1_val]

/-- **L-P1 (storage to value).** If the wide sum is a sum of raw products of
storage words `aₖ·R mod P` and `bₖ·R mod P`, the reduced word represents
`∑ aₖ bₖ mod P`: `gfp.Fp.value` of the result is that residue.

Refinement anchors: `test_storage_domain_product_sum_matches_canonical_dot` and
`test_montgomery_dot_product_chunk_boundaries` in the test module of
`crates/gf2-core/src/gfp/mod.rs`. -/
theorem reduce_product_sum_wide_value {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hmont : gfp.use_specialized_storage P = ok false) {n : ℕ} (a b : Fin n → ℕ)
    (x y : Fin n → Std.U64) (hx : ∀ k, (x k).val = a k * 2 ^ 64 % P.val)
    (hy : ∀ k, (y k).val = b k * 2 ^ 64 % P.val) (wide : Std.U128)
    (hwide : wide.val = ∑ k, (x k).val * (y k).val) :
    ∃ z v, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.reduce_product_sum_wide P d wide
      = ok z ∧ gfp.Fp.value d z = ok v ∧ v.val = (∑ k, a k * b k) % P.val := by
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := reduce_product_sum_wide_spec d hP hP2 hmont wide
  obtain ⟨v, hv_eq, hv_lt, hv_val⟩ := MontRoundtrip.from_mont_value hP hP2 hr_lt
  have hne : P ≠ 2#u64 := by
    intro h; apply hP2; rw [h]; rfl
  refine ⟨r, v, hr_eq, ?_, ?_⟩
  · unfold gfp.Fp.value
    simp only [gfp.Fp.uncurry_fst, hne, ite_false, hmont, bind_ok, Bool.false_eq_true]
    exact hv_eq
  · have hcop : Nat.Coprime (2 ^ 64 * 2 ^ 64) P.val :=
      Nat.coprime_mul_iff_left.mpr ⟨MontArith.R_coprime_P hP hP2, MontArith.R_coprime_P hP hP2⟩
    have hmod : v.val * (2 ^ 64 * 2 ^ 64) ≡ (∑ k, a k * b k) * (2 ^ 64 * 2 ^ 64) [MOD P.val] := by
      have e1 : v.val * 2 ^ 64 ≡ r.1.val [MOD P.val] := by
        unfold Nat.ModEq; rw [hv_val, Nat.mod_eq_of_lt hr_lt]
      have e2 : r.1.val * 2 ^ 64 ≡ wide.val [MOD P.val] := hr_val
      have e3 : wide.val ≡ (∑ k, a k * b k) * (2 ^ 64 * 2 ^ 64) [MOD P.val] := by
        rw [hwide, ← ZMod.natCast_eq_natCast_iff]
        push_cast
        rw [Finset.sum_mul]
        refine Finset.sum_congr rfl fun k _ => ?_
        rw [hx k, hy k, ZMod.natCast_mod, ZMod.natCast_mod]
        push_cast
        ring
      calc v.val * (2 ^ 64 * 2 ^ 64) = (v.val * 2 ^ 64) * 2 ^ 64 := by ring
        _ ≡ r.1.val * 2 ^ 64 [MOD P.val] := Nat.ModEq.mul_right _ e1
        _ ≡ wide.val [MOD P.val] := e2
        _ ≡ _ [MOD P.val] := e3
    have hc := Nat.ModEq.cancel_right_of_coprime (by
      rw [Nat.gcd_comm]; exact hcop) hmod
    unfold Nat.ModEq at hc
    rw [← hc, Nat.mod_eq_of_lt hv_lt]

open Classical in
/-- The extracted `redc` as a function on ℕ, zero where it is not defined. -/
def extractedRedc (P : Std.U64) (t : ℕ) : ℕ :=
  if h : ∃ r : Std.U64, ∃ hb : t < 2 ^ 128,
      gfp.montgomery.redc P (UScalar.ofNatCore (ty := .U128) t hb) = ok r
  then (Classical.choose h).val else 0

/-- The extracted `redc` meets `RedcSpec`, so `reduceSum_spec` applies to the
block kernel's REDC.

Refinement anchors: those of `reduceSum_spec`. -/
theorem extractedRedc_spec {P : Std.U64} (hP : ValidPrime P) (hP2 : P.val ≠ 2) :
    RedcSpec (extractedRedc P) P.val := by
  intro t ht
  have hb : t < 2 ^ 128 := lt_of_lt_of_le ht (by
    have := hP.2.2
    calc P.val * 2 ^ 64 ≤ 2 ^ 63 * 2 ^ 64 := Nat.mul_le_mul_right _ this
      _ ≤ 2 ^ 128 := by norm_num)
  have hval : (UScalar.ofNatCore (ty := .U128) t hb).val = t := UScalar.ofNatCore_val_eq hb
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ :=
    MontRoundtrip.redc_value_spec hP hP2 (t := UScalar.ofNatCore (ty := .U128) t hb)
      (by rw [hval]; exact ht)
  have hex : ∃ r : Std.U64, ∃ hb : t < 2 ^ 128,
      gfp.montgomery.redc P (UScalar.ofNatCore (ty := .U128) t hb) = ok r := ⟨r, hb, hr_eq⟩
  have hchoose : Classical.choose hex = r := by
    obtain ⟨_, hc⟩ := Classical.choose_spec hex
    exact Result.ok_injective (hc.symm.trans hr_eq)
  unfold extractedRedc
  rw [dite_eq_left hex, hchoose]
  refine ⟨hr_lt, ?_⟩
  unfold Nat.ModEq
  rw [hr_val, hval]

end ProductSumReduction
