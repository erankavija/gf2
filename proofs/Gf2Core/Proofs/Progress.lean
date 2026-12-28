/-
  Gf2Core.Proofs.Progress — Result elimination (step) lemmas

  For each Aeneas-generated gfp function, proves it returns `ok` (not `fail`)
  when inputs satisfy ValidPrime and elements are in range [0, P).
  These lemmas let us extract pure functions from the Result monad.
-/
import Aeneas
import Gf2Core.Proofs.ResultSpec
import Gf2Core.Funs
import Gf2Core.Proofs.Defs
import Gf2Core.Proofs.ModArith
import Gf2Core.Proofs.Specialized

open Aeneas Aeneas.Std Result ControlFlow Error Aeneas.Std.WP
open gf2_core

set_option maxHeartbeats 1600000

noncomputable section

namespace FpProgress

/-! ## @[step] lemmas for FunsExternal definitions

These let the `step` tactic reason through our custom defs. -/

-- New Aeneas Std (0f99a049): `core.num.U64.overflowing_sub` is now a PURE function
-- `U64 → U64 → (U64 × Bool)` (was `Result (U64 × Bool)`), tagged `@[step_pure_def]`,
-- so `step`/`step` steps it natively as a pure value. The previous `⦃ ⦄` WP
-- `@[step]` spec is therefore obsolete; the pure value equation lives in
-- `overflowing_sub_val` below.

@[step]
theorem wrapping_neg_spec (x : Std.U64) :
    core.num.U64.wrapping_neg x ⦃ r =>
      r = UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) x ⦄ := by
  simp only [core.num.U64.wrapping_neg, spec_ok]

/-! ## BitVec helpers for conditional subtraction pattern -/

theorem bv_allOnes_and {n : ℕ} (x : BitVec n) : BitVec.allOnes n &&& x = x := by
  ext i; simp [BitVec.getLsbD_and, BitVec.getLsbD_allOnes]

theorem bv_zero_and {n : ℕ} (x : BitVec n) : (0 : BitVec n) &&& x = 0 := by
  ext i; simp [BitVec.getLsbD_and]

/-- wrapping_add with zero is identity on val -/
theorem wrapping_add_zero_val (a : Std.U64) :
    (UScalar.wrapping_add a (⟨0#64⟩ : Std.U64)).val = a.val := by
  rw [UScalar.wrapping_add_val_eq]
  have h0 : (⟨0#64⟩ : Std.U64).val = 0 := by native_decide
  rw [h0, Nat.add_zero]
  exact Nat.mod_eq_of_lt a.hSize

/-- BitVec sub to Nat sub when x >= P -/
theorem bv_sub_toNat (x P : Std.U64) (h : P.val ≤ x.val) :
    (⟨x.bv - P.bv⟩ : Std.U64).val = x.val - P.val := by
  show (x.bv - P.bv).toNat = x.bv.toNat - P.bv.toNat
  exact BitVec.toNat_sub_of_le (show P.bv.toNat ≤ x.bv.toNat from h)

/-- The branchless conditional subtraction pattern used by mont_add, mont_sub, and redc.
    Given x < 2P, produces a value < P (either x or x - P). -/
theorem cond_sub_val (x P : Std.U64) (hx : x.val < 2 * P.val) :
    let result : Std.U64 := ⟨x.bv - P.bv⟩
    let borrow : Bool := decide (x.val < P.val)
    let i : Std.U64 := UScalar.cast_fromBool .U64 borrow
    let neg_i : Std.U64 := UScalar.wrapping_sub ⟨0#64⟩ i
    let correction : Std.U64 := neg_i &&& P
    (UScalar.wrapping_add result correction).val < P.val := by
  simp only
  by_cases h : x.val < P.val
  · simp only [h, decide_true]
    have : UScalar.cast_fromBool .U64 true = (⟨1#64⟩ : Std.U64) := by native_decide
    rw [this]
    have : UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) (⟨1#64⟩ : Std.U64) =
           ⟨BitVec.allOnes 64⟩ := by native_decide
    rw [this]
    have : ((⟨BitVec.allOnes 64⟩ : Std.U64) &&& P) = P := by
      show (⟨BitVec.allOnes 64 &&& P.bv⟩ : UScalar .U64) = P
      congr 1; exact bv_allOnes_and P.bv
    rw [this]
    suffices (UScalar.wrapping_add (⟨x.bv - P.bv⟩ : Std.U64) P).val = x.val by rw [this]; exact h
    show (UScalar.wrapping_add (⟨x.bv - P.bv⟩ : Std.U64) P).bv.toNat = x.bv.toNat
    congr 1; change (x.bv - P.bv) + P.bv = x.bv; bv_omega
  · push_neg at h
    simp only [show ¬(x.val < P.val) from not_lt.mpr h, decide_false]
    have : UScalar.cast_fromBool .U64 false = (⟨0#64⟩ : Std.U64) := by native_decide
    rw [this]
    have : UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) (⟨0#64⟩ : Std.U64) = (⟨0#64⟩ : Std.U64) := by
      native_decide
    rw [this]
    have : ((⟨0#64⟩ : Std.U64) &&& P) = (⟨0#64⟩ : Std.U64) := by
      show (⟨(0 : BitVec 64) &&& P.bv⟩ : UScalar .U64) = ⟨0#64⟩
      congr 1; exact bv_zero_and P.bv
    rw [this, wrapping_add_zero_val, bv_sub_toNat x P h]; omega

/-- The branchless conditional add-back pattern used by mont_sub.
    Given a, b < P and P ≤ 2^63, computes a - b mod P via wrapping subtraction
    and conditional add-back of P. -/
theorem cond_add_back_val (a b P : Std.U64)
    (ha : a.val < P.val) (hb : b.val < P.val) (hP : P.val ≤ 2 ^ 63) :
    let result : Std.U64 := ⟨a.bv - b.bv⟩
    let borrow : Bool := decide (a.val < b.val)
    let i : Std.U64 := UScalar.cast_fromBool .U64 borrow
    let neg_i : Std.U64 := UScalar.wrapping_sub ⟨0#64⟩ i
    let correction : Std.U64 := neg_i &&& P
    (UScalar.wrapping_add result correction).val < P.val := by
  simp only
  by_cases h : a.val < b.val
  · -- borrow = true, correction = P, result = wrapping(a - b)
    -- Final: wrapping_add (a wrapping- b) P
    -- At bv level: (a.bv - b.bv) + P.bv, and .toNat = P - (b - a) < P
    simp only [h, decide_true]
    have : UScalar.cast_fromBool .U64 true = (⟨1#64⟩ : Std.U64) := by native_decide
    rw [this]
    have : UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) (⟨1#64⟩ : Std.U64) =
           ⟨BitVec.allOnes 64⟩ := by native_decide
    rw [this]
    have : ((⟨BitVec.allOnes 64⟩ : Std.U64) &&& P) = P := by
      show (⟨BitVec.allOnes 64 &&& P.bv⟩ : UScalar .U64) = P
      congr 1; exact bv_allOnes_and P.bv
    rw [this]
    -- Goal: (UScalar.wrapping_add ⟨a.bv - b.bv⟩ P).val < P.val
    -- bv_omega needs to know that .bv.toNat = .val for UScalar
    show (UScalar.wrapping_add (⟨a.bv - b.bv⟩ : Std.U64) P).bv.toNat < P.bv.toNat
    change ((a.bv - b.bv) + P.bv).toNat < P.bv.toNat
    have : a.bv.toNat = a.val := rfl
    have : b.bv.toNat = b.val := rfl
    have : P.bv.toNat = P.val := rfl
    bv_omega
  · -- borrow = false, correction = 0, result = a - b
    push_neg at h
    simp only [show ¬(a.val < b.val) from not_lt.mpr h, decide_false]
    have : UScalar.cast_fromBool .U64 false = (⟨0#64⟩ : Std.U64) := by native_decide
    rw [this]
    have : UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) (⟨0#64⟩ : Std.U64) = (⟨0#64⟩ : Std.U64) := by
      native_decide
    rw [this]
    have : ((⟨0#64⟩ : Std.U64) &&& P) = (⟨0#64⟩ : Std.U64) := by
      show (⟨(0 : BitVec 64) &&& P.bv⟩ : UScalar .U64) = ⟨0#64⟩
      congr 1; exact bv_zero_and P.bv
    rw [this, wrapping_add_zero_val, bv_sub_toNat a b h]; omega

/-! ## Existential form helpers (for theorems not using step tactic) -/

theorem wrapping_neg_ok (x : Std.U64) :
    ∃ r, core.num.U64.wrapping_neg x = ok r :=
  ⟨_, rfl⟩

theorem wrapping_neg_val (x : Std.U64) :
    core.num.U64.wrapping_neg x = ok (UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) x) := rfl

-- New Aeneas Std (0f99a049): `overflowing_sub` is a pure `(U64 × Bool)` value (not a
-- `Result`); the borrow flag `BitVec.usubOverflow x.bv y.bv` is `decide (x.val < y.val)`.
theorem overflowing_sub_val (x y : Std.U64) :
    core.num.U64.overflowing_sub x y = (⟨x.bv - y.bv⟩, decide (x.val < y.val)) := rfl

/-! ## compute_p_inv step -/

/-- The P_INV computation terminates and produces a result for any input. -/
theorem compute_p_inv_loop_progress (p inv : Std.U64) (i : Std.I32)
    (hi : i.val ≤ 6) :
    ∃ r, gfp.montgomery.compute_p_inv_loop p inv i = ok r := by
  have hspec : gfp.montgomery.compute_p_inv_loop p inv i ⦃ fun _ => True ⦄ := by
    unfold gfp.montgomery.compute_p_inv_loop
    apply loop.spec
      (measure := fun ((_, i1) : Std.U64 × Std.I32) => (6 - i1.val).toNat)
      (inv := fun ((_, i1) : Std.U64 × Std.I32) => i1.val ≤ 6)
    · intro ⟨inv1, i1⟩ hinv
      simp only at hinv
      dsimp only
      simp only [gfp.montgomery.compute_p_inv_loop.body]
      by_cases hlt : i1 < 6#i32
      · simp only [hlt, ite_true]
        step as ⟨i2, hi2⟩
        step as ⟨i3, hi3⟩
        step as ⟨inv2, hinv2⟩
        step as ⟨i4, hi4⟩
        have hi1_lt : i1.val < 6 := by scalar_tac
        constructor
        · omega
        · show (6 - i4.val).toNat < (6 - i1.val).toNat; omega
      · simp only [hlt, ite_false, spec_ok]
    · exact hi
  obtain ⟨r, hr, _⟩ := result_spec_exists hspec
  exact ⟨r, hr⟩

theorem compute_p_inv_progress (p : Std.U64) :
    ∃ r, gfp.montgomery.compute_p_inv p = ok r := by
  unfold gfp.montgomery.compute_p_inv
  obtain ⟨inv, hinv⟩ := compute_p_inv_loop_progress p 1#u64 0#i32 (by decide)
  simp only [hinv, bind_ok]
  exact wrapping_neg_ok inv

@[step]
theorem p_inv_progress {P : Std.U64} :
    gfp.montgomery.MontConsts.P_INV P ⦃ fun _ => True ⦄ := by
  simp only [gfp.montgomery.MontConsts.P_INV]
  obtain ⟨r, hr⟩ := compute_p_inv_progress P
  rw [hr]; simp only [spec_ok]

/-! ## REDC step -/

/-- REDC returns ok when inputs satisfy the Montgomery precondition.
    Precondition: t < P * 2^64, which ensures no U128 overflow in t + m*P. -/
@[step]
theorem redc_progress {P : Std.U64} {t : Std.U128}
    (hP : ValidPrime P) (ht : t.val < P.val * 2 ^ 64) :
    gfp.montgomery.redc P t ⦃ r => r.val < P.val ⦄ := by
  unfold gfp.montgomery.redc
  step as ⟨t_lo, ht_lo⟩
  step as ⟨p_inv, _⟩
  step as ⟨m, hm⟩
  step as ⟨i1, hi1⟩
  step as ⟨i2, hi2⟩
  step as ⟨mp, hmp⟩
  step as ⟨i3, hi3⟩
  step as ⟨i4, hi4⟩
  step as ⟨u, hu⟩
  -- New Aeneas Std (0f99a049): `overflowing_sub` is pure; `overflowing_sub_val` gives
  -- the unconditional `(⟨u.bv - P.bv⟩, decide (u.val < P.val))`. Rewrite it and fold
  -- the `lift` bind so `result`/`borrow` are these explicit components.
  rw [overflowing_sub_val]
  simp only [lift, bind_ok]
  -- Goal: (let (result, borrow) := (⟨u.bv - P.bv⟩, decide (u.val < P.val));
  --        do i6 ← wrapping_neg (cast_fromBool borrow); ok (wrapping_add result (i6 &&& P)))
  --       ⦃ r => r.val < P.val ⦄. `change` exposes the projected (let-free) form.
  change spec (do
      let i6 ← core.num.U64.wrapping_neg
        (UScalar.cast_fromBool .U64 (decide (u.val < P.val)))
      ok (core.num.U64.wrapping_add (⟨u.bv - P.bv⟩ : Std.U64) (i6 &&& P))) _
  step as ⟨neg_i, hneg_i⟩
  rw [hneg_i]
  -- `step` + `spec_ok` (@[simp]) reduce the WP to the `cond_sub_val` conclusion:
  -- `(wrapping_add ⟨u.bv - P.bv⟩ ((wrapping_sub 0 (cast_fromBool (decide …))) &&& P)).val < P.val`.
  apply cond_sub_val
  -- Prove u.val < 2 * P.val via REDC bound chain
  have h_i1_val : i1.val = m.val := by rw [hi1]; exact U64.cast_U128_val_eq m
  have h_i2_val : i2.val = P.val := by rw [hi2]; exact U64.cast_U128_val_eq P
  have hmp_val : mp.val = m.val * P.val := by rw [hmp, h_i1_val, h_i2_val]
  have hP_pos : 0 < P.val := by omega
  have hmp_lt : mp.val < 2^64 * P.val := by
    rw [hmp_val]; exact Nat.mul_lt_mul_of_pos_right m.hBounds hP_pos
  have hi3_lt : i3.val < 2 * P.val * 2^64 := by rw [hi3]; omega
  have hi4_lt : i4.val < 2 * P.val := by
    rw [hi4, Nat.shiftRight_eq_div_pow]
    exact Nat.div_lt_of_lt_mul (by ring_nf; linarith)
  have : u.val = i4.val := by
    rw [hu]; exact UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i4 (by
      have := hP.2.2; scalar_tac)
  rw [this]; exact hi4_lt

/-! ## to_mont / from_mont step -/

@[step]
theorem compute_r_mod_p_progress {P : Std.U64} (hP : ValidPrime P) :
    gfp.montgomery.compute_r_mod_p P ⦃ r => r.val < P.val ⦄ := by
  unfold gfp.montgomery.compute_r_mod_p
  step as ⟨i, hi⟩         -- 1 <<< 64
  step as ⟨i1, hi1⟩       -- cast U128 P
  step as ⟨i2, hi2⟩       -- i % i1 (checked rem, divisor nonzero auto-resolved)
  have hi_val : i.val = 2^64 := by rw [hi]; native_decide
  have hi1_val : i1.val = P.val := by rw [hi1]; exact U64.cast_U128_val_eq P
  have hi2_val : i2.val = 2^64 % P.val := by rw [hi2, hi_val, hi1_val]
  have hlt : i2.val < P.val := by
    rw [hi2_val]; exact Nat.mod_lt _ (by have := hP.2.1; omega)
  have : P.val ≤ 2^63 := hP.2.2
  have : (UScalar.cast .U64 i2).val = i2.val :=
    UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i2 (by scalar_tac)
  rw [this]; exact hlt

@[step]
theorem compute_r2_mod_p_progress {P : Std.U64} (hP : ValidPrime P) :
    gfp.montgomery.compute_r2_mod_p P ⦃ r => r.val < P.val ⦄ := by
  unfold gfp.montgomery.compute_r2_mod_p
  step as ⟨i, hi⟩         -- compute_r_mod_p P: i.val < P.val
  step as ⟨r, hr⟩         -- cast U128 i
  step as ⟨i1, hi1⟩       -- r * r (checked U128 mul, auto-resolved)
  step as ⟨i2, hi2⟩       -- cast U128 P
  step as ⟨i3, hi3⟩       -- i1 % i2 (divisor nonzero auto-resolved)
  have hi2_val : i2.val = P.val := by rw [hi2]; exact U64.cast_U128_val_eq P
  have hi3_lt : i3.val < P.val := by
    rw [hi3, hi2_val]; exact Nat.mod_lt _ (by have := hP.2.1; omega)
  have : P.val ≤ 2^63 := hP.2.2
  have : (UScalar.cast .U64 i3).val = i3.val :=
    UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i3 (by scalar_tac)
  rw [this]; exact hi3_lt

@[step]
theorem r2_mod_p_progress {P : Std.U64} (hP : ValidPrime P) :
    gfp.montgomery.MontConsts.R2_MOD_P P ⦃ r => r.val < P.val ⦄ := by
  simp only [gfp.montgomery.MontConsts.R2_MOD_P]
  exact compute_r2_mod_p_progress hP

@[step]
theorem from_mont_progress {P : Std.U64} {a : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) :
    gfp.montgomery.from_mont P a ⦃ r => r.val < P.val ⦄ := by
  unfold gfp.montgomery.from_mont
  step as ⟨i, hi⟩         -- cast U128 a
  step                     -- redc P i
  · -- redc precondition: i.val < P.val * 2^64
    have : i.val = a.val := by rw [hi]; exact U64.cast_U128_val_eq a
    have : 1 < P.val := hP.2.1
    nlinarith

@[step]
theorem to_mont_progress {P : Std.U64} {a : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) :
    gfp.montgomery.to_mont P a ⦃ r => r.val < P.val ⦄ := by
  unfold gfp.montgomery.to_mont
  step as ⟨i, hi⟩         -- cast U128 a
  step as ⟨i1, hi1⟩       -- R2_MOD_P P: i1.val < P.val
  step as ⟨i2, hi2⟩       -- cast U128 i1
  step as ⟨i3, hi3⟩       -- i * i2 (checked U128 mul)
  step                     -- redc P i3 (precondition auto-resolved)
  assumption

/-! ## Arithmetic operation step -/

theorem mont_add_progress {P : Std.U64} {a b : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) (hb : b.val < P.val) :
    ∃ r, gfp.montgomery.mont_add P a b = ok r ∧ r.val < P.val := by
  have hspec : gfp.montgomery.mont_add P a b ⦃ r => r.val < P.val ⦄ := by
    unfold gfp.montgomery.mont_add
    step as ⟨sum, hsum⟩
    have hsum_lt : sum.val < 2 * P.val := by omega
    -- New Aeneas Std (0f99a049): `overflowing_sub` is pure; rewrite it to the explicit
    -- `(⟨sum.bv - P.bv⟩, decide (sum.val < P.val))`, fold the `lift`, then `change`
    -- exposes the let-free form; `step` the `wrapping_neg` and apply `cond_sub_val`.
    rw [overflowing_sub_val]
    simp only [lift, bind_ok]
    change spec (do
        let i1 ← core.num.U64.wrapping_neg
          (UScalar.cast_fromBool .U64 (decide (sum.val < P.val)))
        ok (core.num.U64.wrapping_add (⟨sum.bv - P.bv⟩ : Std.U64) (i1 &&& P))) _
    step as ⟨neg_i, hneg_i⟩
    rw [hneg_i]
    exact cond_sub_val sum P hsum_lt
  exact result_spec_exists hspec

theorem mont_sub_progress {P : Std.U64} {a b : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) (hb : b.val < P.val) :
    ∃ r, gfp.montgomery.mont_sub P a b = ok r ∧ r.val < P.val := by
  have hspec : gfp.montgomery.mont_sub P a b ⦃ r => r.val < P.val ⦄ := by
    unfold gfp.montgomery.mont_sub
    -- New Aeneas Std (0f99a049): `overflowing_sub` is pure; rewrite it to the explicit
    -- `(⟨a.bv - b.bv⟩, decide (a.val < b.val))`, fold the `lift`, then `change`
    -- exposes the let-free form; `step` the `wrapping_neg` and apply `cond_add_back_val`.
    rw [overflowing_sub_val]
    simp only [lift, bind_ok]
    change spec (do
        let i1 ← core.num.U64.wrapping_neg
          (UScalar.cast_fromBool .U64 (decide (a.val < b.val)))
        ok (core.num.U64.wrapping_add (⟨a.bv - b.bv⟩ : Std.U64) (i1 &&& P))) _
    step as ⟨neg_i, hneg_i⟩
    rw [hneg_i]
    exact cond_add_back_val a b P ha hb hP.2.2
  exact result_spec_exists hspec

/-! ## Specialized-arithmetic helpers (proven, no axioms)

`use_specialized_storage` totality, `specialized_mul` full modular
correctness, and the `inv_loop` result bound are all *proven* in
`Gf2Core.Proofs.Specialized` (`use_specialized_storage_total`,
`specialized_mul_correct`, `inv_loop_bound`) — composed from the proven
`classify_spec` + Mersenne/Proth reducer-correctness lemmas + the single
clause-(c) dispatch-threading axiom (issue 2e544a34). The three rejected
attempt-1 axioms that previously sat here
(`use_specialized_storage_ok`/`specialized_mul_lt`/`inv_loop_lt`) are
deleted; the lemmas below now consume the proven versions. -/

/-- Helper: the redc precondition holds for products of values less than P.
    Placed here so it's available for mul_progress below. -/
private lemma redc_precond' {P : Std.U64} {a b : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) (hb : b.val < P.val)
    (i2 : Std.U128) (hi2 : i2.val = a.val * b.val) :
    i2.val < P.val * 2 ^ 64 := by
  rw [hi2]
  calc a.val * b.val < P.val * P.val := Nat.mul_lt_mul_of_lt_of_lt ha hb
    _ ≤ P.val * 2 ^ 63 := Nat.mul_le_mul_left _ hP.2.2
    _ < P.val * 2 ^ 64 := by have := hP.2.1; omega

theorem mul_progress {M : Type _} {P : Std.U64} (d : field.resources.ResourceMarker M)
    {x y : gfp.Fp M P}
    (hP : ValidPrime P) (hx : x.1.val < P.val) (hy : y.1.val < P.val)
    (hP2 : P.val ≠ 2) :
    ∃ z, gfp.Fp.Insts.CoreOpsArithMulFpFp.mul d x y = ok z ∧
      z.1.val < P.val := by
  unfold gfp.Fp.Insts.CoreOpsArithMulFpFp.mul
  simp only [gfp.Fp.uncurry_fst]
  -- P ≠ 2 branch
  simp only [show ¬(P = 2#u64) from fun h => hP2 (congrArg UScalar.val h ▸ rfl), ite_false]
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  simp only [hb_spec, bind_ok]
  by_cases hspec : b_spec = true
  · -- specialized branch
    simp only [hspec, ite_true]
    obtain ⟨r, hr_eq, hr_lt, _⟩ := Specialized.specialized_mul_correct hP hx hy
    exact ⟨_, by rw [hr_eq, bind_ok]; exact rfl, hr_lt⟩
  · -- montgomery branch
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf; rw [if_neg (by decide)]
    apply result_spec_exists
    step as ⟨i, hi⟩
    step as ⟨i1, hi1⟩
    step as ⟨i2, hi2⟩
    have ha128 : i.val = x.1.val := by rw [hi]; exact U64.cast_U128_val_eq x.1
    have hb128 : i1.val = y.1.val := by rw [hi1]; exact U64.cast_U128_val_eq y.1
    have hprod_bound : i2.val < P.val * 2 ^ 64 :=
      redc_precond' hP hx hy i2 (by rw [hi2, ha128, hb128])
    step as ⟨r, hr⟩
    exact (spec_ok _).mpr hr

/-- `neg` returns its input on zero and packs `P - x.1` otherwise. -/
theorem neg_progress {M : Type _} {P : Std.U64} (d : field.resources.ResourceMarker M)
    {x : gfp.Fp M P}
    (_hP : ValidPrime P) (hx : x.1.val < P.val) :
    ∃ z, gfp.Fp.Insts.CoreOpsArithNegFp.neg d x = ok z ∧
      z.1.val < P.val ∧ (x.1.val = 0 → z = x) ∧
      (x.1.val ≠ 0 → z.1.val = P.val - x.1.val) := by
  unfold gfp.Fp.Insts.CoreOpsArithNegFp.neg
  simp only [gfp.Fp.uncurry_fst]
  split
  case isTrue h => exact ⟨x, rfl, hx, fun _ => rfl, fun hne => absurd (by simp [h]) hne⟩
  case isFalse h =>
    have h0val : (⟨0#64⟩ : U64).val = 0 := by decide
    have hane : x.1.val ≠ 0 := by
      intro heq; apply h
      exact UScalar.val_eq_imp x.1 ⟨0#64⟩ (by rw [h0val]; exact heq)
    apply result_spec_exists
    step as ⟨i1, hi1⟩
    refine (spec_ok _).mpr ⟨?_, fun h0 => absurd h0 hane, fun _ => hi1⟩
    show i1.val < P.val
    omega

/-! ## Fp.new and Fp.value step -/

theorem fp_new_progress {M : Type _} {P : Std.U64} (d : field.resources.ResourceMarker M)
    (hP : ValidPrime P) (v : Std.U64) (hP2 : P.val ≠ 2) :
    ∃ x, gfp.Fp.new P d v = ok x ∧ x.1.val < P.val := by
  unfold gfp.Fp.new
  -- VALIDATED succeeds
  have hval : gfp.Fp.VALIDATED P d ⦃ fun _ => True ⦄ := FpVal.validated_progress d hP
  obtain ⟨_, hval_eq, _⟩ := result_spec_exists hval
  simp only [hval_eq, bind_ok]
  -- v % P succeeds and reduced < P
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  have hmod : ∃ reduced, v % P = ok reduced ∧ reduced.val < P.val := by
    apply result_spec_exists
    step as ⟨r, hr⟩
    rw [hr]; exact Nat.mod_lt _ hP_pos
  obtain ⟨reduced, hred_eq, hred_lt⟩ := hmod
  simp only [hred_eq, bind_ok]
  -- P ≠ 2 branch
  simp only [show ¬(P = 2#u64) from fun h => hP2 (congrArg UScalar.val h ▸ rfl), ite_false]
  -- use_specialized_storage
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  simp only [hb_spec, bind_ok]
  by_cases hspec : b_spec = true
  · -- specialized: return reduced
    simp only [hspec, ite_true]
    exact ⟨_, rfl, hred_lt⟩
  · -- montgomery: to_mont
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf; rw [if_neg (by decide)]
    obtain ⟨r, hr_eq, hr_lt⟩ := result_spec_exists (to_mont_progress hP hred_lt)
    exact ⟨_, by rw [hr_eq, bind_ok]; exact rfl, hr_lt⟩

theorem fp_value_progress {M : Type _} {P : Std.U64} (d : field.resources.ResourceMarker M)
    {x : gfp.Fp M P}
    (hP : ValidPrime P) (hx : x.1.val < P.val) (hP2 : P.val ≠ 2) :
    ∃ v, gfp.Fp.value d x = ok v ∧ v.val < P.val := by
  unfold gfp.Fp.value
  simp only [gfp.Fp.uncurry_fst]
  -- P ≠ 2 branch
  simp only [show ¬(P = 2#u64) from fun h => hP2 (congrArg UScalar.val h ▸ rfl), ite_false]
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  simp only [hb_spec, bind_ok]
  by_cases hspec : b_spec = true
  · -- specialized: return self (< P by assumption)
    simp only [hspec, ite_true]
    exact ⟨x.1, rfl, hx⟩
  · -- montgomery: from_mont
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf; rw [if_neg (by decide)]
    exact result_spec_exists (from_mont_progress hP hx)

/-! ## max_unreduced_additions step -/

@[step]
theorem max_unreduced_additions_progress {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) (hP : ValidPrime P) :
    gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions P d
    ⦃ fun _ => True ⦄ := by
  unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions
  step as ⟨i, hi⟩          -- cast U128 P
  have hi_val : i.val = P.val := by rw [hi]; exact U64.cast_U128_val_eq P
  step as ⟨i1, hi1, _⟩     -- i - 1#u128 (side condition auto-resolved)
  step as ⟨i2, hi2⟩        -- cast U128 P
  have hi2_val : i2.val = P.val := by rw [hi2]; exact U64.cast_U128_val_eq P
  step as ⟨i3, hi3, _⟩     -- i2 - 1#u128; auto-closed
  step as ⟨max_product, hmp⟩  -- i1 * i3
  · -- (P-1) * (P-1) ≤ U128.max
    have hi1_val : i1.val = P.val - 1 := by omega
    have hi3_val : i3.val = P.val - 1 := by omega
    rw [hi1_val, hi3_val]
    exact MontArith.p_minus_one_sq_le_u128_max hP
  by_cases hmp0 : max_product = 0#u128
  · simp [hmp0, spec_ok]
  · simp only [show ¬(max_product = 0#u128) from hmp0, ite_false]
    step as ⟨k, hk⟩       -- U128.MAX / max_product
    step as ⟨i4, hi4⟩     -- cast U128 Usize.MAX
    by_cases hgt : k > i4
    · simp [hgt, spec_ok]
    · simp [hgt, spec_ok]

/-! ## mod_pow_mont step -/

/-- Helper: the redc precondition holds for products of values less than P. -/
lemma redc_precond {P : Std.U64} {i3 : Std.U128} {a b : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) (hb : b.val < P.val)
    (hi3 : i3.val = a.val * b.val) :
    i3.val < P.val * 2 ^ 64 := by
  rw [hi3]
  calc a.val * b.val < P.val * P.val :=
          Nat.mul_lt_mul_of_lt_of_lt ha hb
    _ ≤ P.val * 2 ^ 63 := Nat.mul_le_mul_left _ hP.2.2
    _ < P.val * 2 ^ 64 := by have := hP.2.1; omega

@[step]
theorem mod_pow_mont_loop_progress {P : Std.U64}
    (hP : ValidPrime P)
    (base exp result : Std.U64)
    (hb : base.val < P.val) (hr : result.val < P.val) :
    gfp.montgomery.mod_pow_mont_loop P base exp result
    ⦃ r => r.val < P.val ⦄ := by
  unfold gfp.montgomery.mod_pow_mont_loop
  apply loop.spec (γ := ℕ)
    (measure := fun ((_, exp1, _) : Std.U64 × Std.U64 × Std.U64) => exp1.val)
    (inv := fun ((base1, _, result1) : Std.U64 × Std.U64 × Std.U64) =>
      base1.val < P.val ∧ result1.val < P.val)
  · intro ⟨base1, exp1, result1⟩ ⟨hb1, hr1⟩
    dsimp only
    simp only [gfp.montgomery.mod_pow_mont_loop.body]
    by_cases hgt : exp1 > 0#u64
    · simp only [hgt, ite_true, Std.lift, bind_ok]
      have hexp1_pos : 0 < exp1.val := by scalar_tac
      -- Split on if (exp1 &&& 1) = 1
      split
      · -- Odd: multiply result by base
        step as ⟨prod, hprod⟩  -- checked U128 mul
        step as ⟨result2, hresult2⟩  -- redc P prod (precondition auto-resolved)
        step as ⟨exp2, hexp2_val, _⟩  -- shift
        have hexp2_lt : exp2.val < exp1.val := by
          simp [hexp2_val, Nat.shiftRight_eq_div_pow]
          exact Nat.div_lt_self hexp1_pos (by norm_num)
        split
        · -- exp2 > 0: square base
          step as ⟨sq, hsq⟩
          step as ⟨base2, hbase2⟩  -- redc (precondition auto-resolved)
          exact ⟨hbase2, hresult2, hexp2_lt⟩
        · -- exp2 = 0: base unchanged
          simp only [spec_ok]
          exact ⟨hb1, hresult2, hexp2_lt⟩
      · -- Even: result unchanged
        step as ⟨exp2, hexp2_val, _⟩  -- shift
        have hexp2_lt : exp2.val < exp1.val := by
          simp [hexp2_val, Nat.shiftRight_eq_div_pow]
          exact Nat.div_lt_self hexp1_pos (by norm_num)
        split
        · -- exp2 > 0: square base
          step as ⟨sq, hsq⟩
          step as ⟨base2, hbase2⟩  -- redc (precondition auto-resolved)
          exact ⟨hbase2, hr1, hexp2_lt⟩
        · -- exp2 = 0: base unchanged
          simp only [spec_ok]
          exact ⟨hb1, hr1, hexp2_lt⟩
    · -- exp = 0: done
      simp only [hgt, ite_false, spec_ok]
      exact hr1
  · exact ⟨hb, hr⟩

theorem mod_pow_mont_progress {P : Std.U64}
    (hP : ValidPrime P)
    (base exp : Std.U64) (hb : base.val < P.val) :
    ∃ r, gfp.montgomery.mod_pow_mont P base exp = ok r ∧ r.val < P.val := by
  have hspec : gfp.montgomery.mod_pow_mont P base exp ⦃ r => r.val < P.val ⦄ := by
    unfold gfp.montgomery.mod_pow_mont
    simp only [gfp.montgomery.MontConsts.R_MOD_P]
    step as ⟨rmod, hrmod⟩  -- compute_r_mod_p
    exact mod_pow_mont_loop_progress hP base exp rmod hb hrmod
  exact result_spec_exists hspec

/-! ## Option.expect step -/

@[step]
theorem option_expect_some_progress {T : Type} (x : T) (msg : Str) :
    core.option.Option.expect (some x) msg ⦃ r => r = x ⦄ := by
  simp only [core.option.Option.expect, Result.ofOption, spec_ok]

/-! ## inv / div step -/

theorem inv_progress {M : Type _} {P : Std.U64} (d : field.resources.ResourceMarker M)
    {x : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (hx : x.1.val < P.val) (hne : x.1.val ≠ 0) :
    ∃ z, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.inv d x
      = ok (some z) ∧ z.1.val < P.val := by
  unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.inv
  simp only [gfp.Fp.uncurry_fst]
  -- self ≠ 0 branch
  simp only [show ¬(x.1 = 0#u64) from fun h => hne (congrArg UScalar.val h ▸ rfl), ite_false]
  -- P ≠ 2 branch
  simp only [show ¬(P = 2#u64) from fun h => hP2 (congrArg UScalar.val h ▸ rfl), ite_false]
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  simp only [hb_spec, bind_ok]
  by_cases hspec : b_spec = true
  · -- specialized branch: use inv_loop
    simp only [hspec, ite_true]
    have hP_pos : 0 < P.val := by have := hP.2.1; omega
    have he : ∃ e, P - 2#u64 = ok e := by
      have hspec2 : P - 2#u64 ⦃ fun _ => True ⦄ := by step
      obtain ⟨e, he_eq, _⟩ := result_spec_exists hspec2
      exact ⟨e, he_eq⟩
    obtain ⟨e, he_eq⟩ := he
    simp only [he_eq, bind_ok]
    have h1 : (1#u64 : Std.U64).val < P.val := by have := hP.2.1; scalar_tac
    obtain ⟨r, hr_eq, hr_lt⟩ := Specialized.inv_loop_bound hP 1#u64 x.1 e h1 hx
    exact ⟨_, by rw [hr_eq, bind_ok]; exact rfl, hr_lt⟩
  · -- montgomery branch: mod_pow_mont
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf; rw [if_neg (by decide)]
    have he : ∃ e, P - 2#u64 = ok e := by
      have hspec2 : P - 2#u64 ⦃ fun _ => True ⦄ := by step
      obtain ⟨e, he_eq, _⟩ := result_spec_exists hspec2
      exact ⟨e, he_eq⟩
    obtain ⟨e, he_eq⟩ := he
    simp only [he_eq, bind_ok]
    obtain ⟨r, hr_eq, hr_lt⟩ := mod_pow_mont_progress hP x.1 e hx
    exact ⟨_, by rw [hr_eq, bind_ok]; exact rfl, hr_lt⟩

theorem div_progress {M : Type _} {P : Std.U64} (d : field.resources.ResourceMarker M)
    {x y : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hx : x.1.val < P.val) (hy : y.1.val < P.val) (hne : y.1.val ≠ 0) :
    ∃ z, gfp.Fp.Insts.CoreOpsArithDivFpFp.div d x y = ok z ∧ z.1.val < P.val := by
  unfold gfp.Fp.Insts.CoreOpsArithDivFpFp.div
  obtain ⟨inv_r, hinv_eq, hinv_lt⟩ := inv_progress d hP hP2 hy hne
  simp only [hinv_eq, bind_ok]
  -- Option.expect (some inv_r)
  simp only [core.option.Option.expect, Result.ofOption, bind_ok]
  -- mul
  exact mul_progress d hP hx hinv_lt hP2

end FpProgress

end
