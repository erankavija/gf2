/-
  Gf2Core.Proofs.MontgomeryRoundtrip — Flagship roundtrip theorem

  Proves that the *actual Rust code* (via Aeneas extraction) correctly
  roundtrips through Montgomery form: from_mont(to_mont(a)) = a.

  Architecture:
  - `p_inv_value_spec` is the single key lemma — it states that the
    Newton iteration computes pinv * P ≡ -1 (mod 2^64).
  - `redc_value_spec` is fully proved from `p_inv_value_spec`, establishing
    that REDC satisfies r · R ≡ t (mod P).
  - `compute_r_mod_p_value`, `compute_r2_mod_p_value`, `r2_mod_p_value` track
    the R² computation values through the monadic chain.
  - `from_mont_value`, `to_mont_value` are fully proved from `redc_value_spec`.
  - `montgomery_roundtrip` chains the above and cancels R² via coprimality.
-/
import Aeneas
import Gf2Core.Proofs.ResultSpec
import Gf2Core.Funs
import Gf2Core.Proofs.Defs
import Gf2Core.Proofs.Progress
import Gf2Core.Proofs.ModArith
import Mathlib.FieldTheory.Finite.Basic

open Aeneas Aeneas.Std Result ControlFlow Error Aeneas.Std.WP
open gf2_core

set_option maxHeartbeats 1600000

noncomputable section

namespace MontRoundtrip

/-- a * (b % n) % n = a * b % n -/
private lemma mul_mod_mod_right (a b n : ℕ) : a * (b % n) % n = a * b % n := by
  conv_lhs => rw [Nat.mul_mod, Nat.mod_mod]; rw [← Nat.mul_mod]

/-- (a % n) * b % n = a * b % n -/
private lemma mod_mul_left (a b n : ℕ) : (a % n) * b % n = a * b % n := by
  rw [Nat.mul_mod (a % n) b n, Nat.mod_mod_of_dvd _ (dvd_refl n), ← Nat.mul_mod]

/-! ## Value-level lemmas for R² computation -/

/-- compute_r_mod_p returns 2^64 mod P -/
private theorem compute_r_mod_p_value {P : Std.U64} (hP : ValidPrime P) :
    ∃ r, gfp.montgomery.compute_r_mod_p P = ok r ∧ r.val = 2 ^ 64 % P.val := by
  have hspec : gfp.montgomery.compute_r_mod_p P ⦃ r => r.val = 2 ^ 64 % P.val ⦄ := by
    unfold gfp.montgomery.compute_r_mod_p
    step as ⟨i, hi⟩
    step as ⟨i1, hi1⟩
    step as ⟨i2, hi2⟩
    have hi_val : i.val = 2 ^ 64 := by rw [hi]; native_decide
    have hi1_val : i1.val = P.val := by rw [hi1]; exact U64.cast_U128_val_eq P
    have hi2_val : i2.val = 2 ^ 64 % P.val := by rw [hi2, hi_val, hi1_val]
    have hP_pos : 0 < P.val := by linarith [hP.2.1]
    have hi2_lt : i2.val < P.val := by rw [hi2_val]; exact Nat.mod_lt _ hP_pos
    have : (UScalar.cast .U64 i2).val = i2.val :=
      UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i2 (by
        have : UScalarTy.U64.numBits = 64 := by decide
        rw [this]; nlinarith [hP.2.2])
    rw [this]; exact hi2_val
  exact result_spec_exists hspec

/-- compute_r2_mod_p returns (2^64)² mod P -/
private theorem compute_r2_mod_p_value {P : Std.U64} (hP : ValidPrime P) :
    ∃ r, gfp.montgomery.compute_r2_mod_p P = ok r ∧ r.val = (2 ^ 64) ^ 2 % P.val := by
  obtain ⟨rmod, hrmod_eq, hrmod_val⟩ := compute_r_mod_p_value hP
  have hP_pos : 0 < P.val := by linarith [hP.2.1]
  have hrmod_lt : rmod.val < P.val := by rw [hrmod_val]; exact Nat.mod_lt _ hP_pos
  unfold gfp.montgomery.compute_r2_mod_p
  simp only [hrmod_eq, bind_ok, lift]
  apply result_spec_exists
  have hrmod128 : (UScalar.cast .U128 rmod : Std.U128).val = rmod.val := U64.cast_U128_val_eq rmod
  have hP128 : (UScalar.cast .U128 P : Std.U128).val = P.val := U64.cast_U128_val_eq P
  step as ⟨sq, hsq⟩
  step as ⟨rem, hrem⟩
  have hsq_val : sq.val = rmod.val * rmod.val := by rw [hsq, hrmod128]
  have hrem_val : rem.val = rmod.val * rmod.val % P.val := by rw [hrem, hsq_val, hP128]
  have hrem_lt : rem.val < P.val := by rw [hrem_val]; exact Nat.mod_lt _ hP_pos
  have hcast : (UScalar.cast .U64 rem).val = rem.val :=
    UScalar.cast_val_mod_pow_of_inBounds_eq .U64 rem (by
      have : UScalarTy.U64.numBits = 64 := by decide
      rw [this]; nlinarith [hP.2.2])
  rw [hcast, hrem_val, hrmod_val]
  have : ((2:ℕ)^64)^2 = (2:ℕ)^64 * (2:ℕ)^64 := by ring
  rw [this]; symm; exact Nat.mul_mod _ _ _

/-- R2_MOD_P returns (2^64)² mod P -/
private theorem r2_mod_p_value {P : Std.U64} (hP : ValidPrime P) :
    ∃ r, gfp.montgomery.MontConsts.R2_MOD_P P = ok r ∧ r.val = (2 ^ 64) ^ 2 % P.val := by
  obtain ⟨r, hr_eq, hr_val⟩ := compute_r2_mod_p_value hP
  refine ⟨r, ?_, hr_val⟩
  simp only [gfp.montgomery.MontConsts.R2_MOD_P]
  exact hr_eq

/-! ## P_INV value specification -/

/-- Newton step on ℤ: if 2^k ∣ P·inv - 1, then 2^(2k) ∣ P·inv·(2 - P·inv) - 1. -/
private lemma newton_step_int (P inv : ℤ) (k : ℕ)
    (h : (2 : ℤ) ^ k ∣ P * inv - 1) :
    (2 : ℤ) ^ (2 * k) ∣ P * inv * (2 - P * inv) - 1 := by
  obtain ⟨m, hm⟩ := h
  exact ⟨-(m ^ 2), by rw [show P * inv = 1 + m * 2 ^ k from by linarith]; ring⟩

/-- If a ≡ 1 (mod 2^k) on ℕ, then 2^k | a - 1 on ℤ. -/
private lemma nat_mod_to_int_dvd (a : ℕ) (k : ℕ) (h : a % 2 ^ k = 1) :
    (2 : ℤ) ^ k ∣ (↑a : ℤ) - 1 := by
  have hd := Nat.div_add_mod a (2 ^ k)
  rw [h] at hd
  set q := a / 2 ^ k
  exact ⟨↑q, by rw [show a = 2 ^ k * q + 1 from by linarith]; push_cast; ring⟩

/-- If 2^k | a - 1 on ℤ, then a*(2-a) ≡ 1 (mod 2^(2k)). -/
private lemma newton_step_mod_eq (a : ℤ) (k : ℕ) (hk_pos : 0 < k)
    (h : (2 : ℤ) ^ k ∣ a - 1) : a * (2 - a) % (2 : ℤ) ^ (2 * k) = 1 := by
  obtain ⟨m, hm⟩ := h
  have hkey : a * (2 - a) = 1 + (2 : ℤ) ^ (2 * k) * (-(m ^ 2)) := by
    rw [show a = 1 + m * 2 ^ k from by linarith]; ring
  rw [hkey, Int.add_mul_emod_self_left]
  apply Int.emod_eq_of_lt (by omega)
  have : (2 : ℕ) ^ 1 ≤ (2 : ℕ) ^ (2 * k) := Nat.pow_le_pow_right (by omega) (by omega)
  exact_mod_cast by linarith

/-- Decompose a*(2+M-b) into a*(2-a) + M-divisible part on ℤ. -/
private lemma newton_step_decomp (a b M : ℤ) (k : ℕ) (hk_le : 2 * k ≤ 64)
    (hb : b = a % M) (hM : M = (2 : ℤ) ^ 64) :
    a * (2 + M - b) % (2 : ℤ) ^ (2 * k) = a * (2 - a) % (2 : ℤ) ^ (2 * k) := by
  have hdvd : (2 : ℤ) ^ (2 * k) ∣ M := by rw [hM]; exact_mod_cast Nat.pow_dvd_pow 2 hk_le
  have hdecomp : a * (2 + M - b) = a * (2 - a) + a * (M + a - b) := by ring
  rw [hdecomp]
  have hM_dvd_extra : (2 : ℤ) ^ (2 * k) ∣ a * (M + a - b) := by
    rw [hb]
    have hediv : M + a - a % M = (1 + a / M) * M := by
      have := Int.mul_ediv_add_emod a M; linarith
    rw [hediv, show a * ((1 + a / M) * M) = a * (1 + a / M) * M from by ring]
    exact dvd_mul_of_dvd_right hdvd _
  obtain ⟨q, hq⟩ := hM_dvd_extra
  rw [hq, Int.add_mul_emod_self_left]

/-- Cast the ℕ Newton expression to ℤ and reduce to a*(2-a) form. -/
private lemma newton_step_cast_reduce (P inv : ℕ) (M : ℕ) (k : ℕ)
    (hk_le : 2 * k ≤ 64) (hM : M = 2 ^ 64) :
    (↑(P * (inv * (2 + M - P * inv % M))) : ℤ) % (2 : ℤ) ^ (2 * k) =
      (↑(P * inv) : ℤ) * (2 - ↑(P * inv)) % (2 : ℤ) ^ (2 * k) := by
  set a := (↑(P * inv) : ℤ)
  set b := (↑(P * inv % M) : ℤ)
  have hb_eq : b = a % ↑M := by simp [a, b, Int.natCast_emod]
  have hmod_le : P * inv % M ≤ 2 + M := by
    have : P * inv % M < M := Nat.mod_lt _ (by rw [hM]; positivity); omega
  have hsub : (↑(2 + M - P * inv % M) : ℤ) = 2 + ↑M - b := by
    rw [Nat.cast_sub hmod_le, Nat.cast_add]; push_cast; simp [b]
  have hcast : (↑(P * (inv * (2 + M - P * inv % M))) : ℤ) = a * (2 + ↑M - b) := by
    simp only [Nat.cast_mul, hsub, a]; ring
  rw [hcast]
  rw [newton_step_decomp a b ↑M k hk_le hb_eq (by push_cast [hM])]

/-- ℤ-based Newton step: if P*inv ≡ 1 (mod 2^k) then
    P*(inv*(2+2^64-P*inv%2^64)) ≡ 1 (mod 2^(2k)). -/
private lemma newton_step_int_mod (P inv k : ℕ) (hk_pos : 0 < k) (hk_le : 2 * k ≤ 64)
    (h : P * inv % 2 ^ k = 1) :
    P * (inv * (2 + 2 ^ 64 - P * inv % 2 ^ 64)) % 2 ^ (2 * k) = 1 := by
  set M := (2 : ℕ) ^ 64 with hM_def
  suffices hsuff : (↑(P * (inv * (2 + M - P * inv % M))) : ℤ) % (↑(2 ^ (2 * k)) : ℤ) = 1 by
    have h1 : (↑(P * (inv * (2 + M - P * inv % M)) % 2 ^ (2 * k)) : ℤ) = 1 := by
      rw [Int.natCast_emod]; exact hsuff
    exact_mod_cast h1
  rw [show (↑(2 ^ (2 * k)) : ℤ) = (2 : ℤ) ^ (2 * k) from by push_cast; ring,
      newton_step_cast_reduce P inv M k hk_le hM_def]
  exact newton_step_mod_eq (↑(P * inv)) k hk_pos (nat_mod_to_int_dvd (P * inv) k h)

/-- Wrapping Newton step on ℕ: if P·inv % 2^k = 1 with 2k ≤ 64, then
    P · (inv · (2 - P·inv) mod 2^64) % 2^(2k) = 1.
    All intermediate values use mod 2^64 (wrapping U64 arithmetic). -/
private lemma compute_p_inv_newton_step (P inv : ℕ) (k : ℕ)
    (hk_pos : 0 < k) (hk_le : 2 * k ≤ 64) (h : P * inv % 2 ^ k = 1) :
    let M := 2 ^ 64
    P * (inv * ((2 + M - P * inv % M) % M) % M) % 2 ^ (2 * k) = 1 := by
  simp only
  have hdvd : 2 ^ (2 * k) ∣ 2 ^ 64 := Nat.pow_dvd_pow 2 hk_le
  -- Strip nested % 2^64 since 2^(2k) | 2^64
  suffices hsuff : P * (inv * (2 + 2 ^ 64 - P * inv % 2 ^ 64)) % 2 ^ (2 * k) = 1 by
    calc P * (inv * ((2 + 2 ^ 64 - P * inv % 2 ^ 64) % 2 ^ 64) % 2 ^ 64) % 2 ^ (2 * k)
        = P * (inv * (2 + 2 ^ 64 - P * inv % 2 ^ 64)) % 2 ^ (2 * k) := by
          conv_lhs =>
            rw [Nat.mul_mod P _ (2 ^ (2 * k)),
                Nat.mod_mod_of_dvd (inv * ((2 + 2 ^ 64 - P * inv % 2 ^ 64) % 2 ^ 64)) hdvd,
                ← Nat.mul_mod P]
            rw [show P * (inv * ((2 + 2 ^ 64 - P * inv % 2 ^ 64) % 2 ^ 64)) =
                     P * inv * ((2 + 2 ^ 64 - P * inv % 2 ^ 64) % 2 ^ 64) from by ring]
            rw [Nat.mul_mod (P * inv) _ (2 ^ (2 * k)),
                Nat.mod_mod_of_dvd _ hdvd, ← Nat.mul_mod]
            rw [show P * inv * (2 + 2 ^ 64 - P * inv % 2 ^ 64) =
                     P * (inv * (2 + 2 ^ 64 - P * inv % 2 ^ 64)) from by ring]
      _ = 1 := hsuff
  exact newton_step_int_mod P inv k hk_pos hk_le h

/-- P is odd for valid primes P ≠ 2. -/
private lemma validPrime_odd {P : Std.U64} (hP : ValidPrime P) (hP2 : P.val ≠ 2) :
    P.val % 2 = 1 := by
  have hp := hP.1
  by_contra heven
  have h0 : P.val % 2 = 0 := by omega
  have h2dvd : 2 ∣ P.val := Nat.dvd_of_mod_eq_zero h0
  cases hp.eq_one_or_self_of_dvd 2 h2dvd with
  | inl h => omega
  | inr h => exact hP2 h.symm

/-- The compute_p_inv loop returns inv with P * inv ≡ 1 (mod 2^64). -/
private theorem compute_p_inv_loop_value_spec {P : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (inv : Std.U64) (i : Std.I32)
    (hi_ge : 0 ≤ i.val) (hi_le : i.val ≤ 6)
    (hinv : P.val * inv.val % 2 ^ (2 ^ i.val.toNat) = 1) :
    ∃ r, gfp.montgomery.compute_p_inv_loop P inv i = ok r ∧
      P.val * r.val % 2 ^ 64 = 1 := by
  unfold gfp.montgomery.compute_p_inv_loop
  apply result_spec_exists
  apply loop.spec
    (measure := fun ((_, i1) : Std.U64 × Std.I32) => (6 - i1.val).toNat)
    (inv := fun ((inv1, i1) : Std.U64 × Std.I32) =>
      0 ≤ i1.val ∧ i1.val ≤ 6 ∧ P.val * inv1.val % 2 ^ (2 ^ i1.val.toNat) = 1)
  · intro ⟨inv1, i1⟩ ⟨hi1_ge, hi1_le, hinv1⟩
    dsimp only
    simp only [gfp.montgomery.compute_p_inv_loop.body]
    by_cases hlt : i1 < 6#i32
    · simp only [hlt, ite_true]
      step as ⟨i2, hi2⟩       -- wrapping_mul P inv1
      step as ⟨i3, hi3⟩       -- wrapping_sub 2 i2
      step as ⟨inv2, hinv2⟩   -- wrapping_mul inv1 i3
      step as ⟨i4, hi4⟩       -- i1 + 1
      have hi1_lt : i1.val < 6 := by scalar_tac
      refine ⟨by omega, by omega, ?_, ?_⟩
      · -- Need: P.val * inv2.val % 2^(2^i4.val.toNat) = 1
        have hi4_eq : i4.val.toNat = i1.val.toNat + 1 := by omega
        rw [hi4_eq, show 2 ^ (i1.val.toNat + 1) = 2 * 2 ^ i1.val.toNat from by ring]
        -- inv2 = wrapping_mul inv1 i3, i3 = wrapping_sub 2 i2, i2 = wrapping_mul P inv1
        have hinv2_val : inv2.val = (inv1.val * i3.val) % 2 ^ 64 := by
          have h := core.num.U64.wrapping_mul_val_eq inv1 i3
          simp only [UScalar.size_UScalarTyU64, U64.size_eq] at h; rw [hinv2]; exact h
        have hi3_val : i3.val = (2 + 2 ^ 64 - i2.val) % 2 ^ 64 := by
          have h := core.num.U64.wrapping_sub_val_eq (2#u64) i2
          simp only [UScalar.size_UScalarTyU64, U64.size_eq] at h
          have h2val : (2#u64 : Std.U64).val = 2 := by native_decide
          have hi2_lt : i2.val < 18446744073709551616 := by
            have := i2.hBounds
            exact this
          have hval : i3.val =
              (2 + 18446744073709551616 - i2.val) % 18446744073709551616 := by
            rw [hi3, h, h2val]
            conv_rhs => rw [Nat.add_sub_assoc (le_of_lt hi2_lt)]
          rw [hval, show (18446744073709551616 : ℕ) = 2 ^ 64 from by norm_num]
        have hi2_val : i2.val = (P.val * inv1.val) % 2 ^ 64 := by
          have h := core.num.U64.wrapping_mul_val_eq P inv1
          simp only [UScalar.size_UScalarTyU64, U64.size_eq] at h; rw [hi2]; exact h
        rw [show P.val * inv2.val = P.val * (inv1.val * i3.val % 2 ^ 64) from by rw [hinv2_val]]
        rw [hi3_val, hi2_val]
        exact compute_p_inv_newton_step P.val inv1.val (2 ^ i1.val.toNat)
          (by positivity)
          (by have : i1.val.toNat ≤ 5 := by omega
              calc 2 * 2 ^ i1.val.toNat ≤ 2 * 2 ^ 5 :=
                    Nat.mul_le_mul_left _ (Nat.pow_le_pow_right (by norm_num) this)
                _ = 64 := by norm_num) hinv1
      · -- Measure decreases
        change (6 - i4.val).toNat < (6 - i1.val).toNat; omega
    · simp only [hlt, ite_false, spec_ok]
      have : i1.val = 6 := by scalar_tac
      have : i1.val.toNat = 6 := by omega
      rw [this, show (2 : ℕ) ^ (2 ^ 6) = 2 ^ 64 from by norm_num] at hinv1
      exact hinv1
  · exact ⟨hi_ge, hi_le, hinv⟩

/-- The P_INV computation produces pinv satisfying pinv * P ≡ -1 (mod 2^64). -/
private theorem p_inv_value_spec {P : Std.U64} (hP : ValidPrime P) (hP2 : P.val ≠ 2) :
    ∃ pinv, gfp.montgomery.MontConsts.P_INV P = ok pinv ∧
      pinv.val * P.val % 2 ^ 64 = 2 ^ 64 - 1 := by
  simp only [gfp.montgomery.MontConsts.P_INV]
  unfold gfp.montgomery.compute_p_inv
  -- Base case: P * 1 % 2^1 = 1 (P is odd)
  have h1val : (1#u64 : Std.U64).val = 1 := by native_decide
  have h0val : (0#i32 : Std.I32).val.toNat = 0 := by native_decide
  have hbase : P.val * (1#u64 : Std.U64).val % 2 ^ (2 ^ (0#i32 : Std.I32).val.toNat) = 1 := by
    rw [h0val, h1val]; simp; exact validPrime_odd hP hP2
  -- Loop gives inv with P * inv % 2^64 = 1
  obtain ⟨inv, hinv_eq, hinv_mod⟩ := compute_p_inv_loop_value_spec hP hP2
    1#u64 0#i32 (by native_decide) (by native_decide) hbase
  simp only [hinv_eq, bind_ok]
  -- wrapping_neg(inv) gives pinv = (2^64 - inv.val) % 2^64
  show ∃ pinv, core.num.U64.wrapping_neg inv = ok pinv ∧ pinv.val * P.val % 2 ^ 64 = 2 ^ 64 - 1
  refine ⟨UScalar.wrapping_sub ⟨0#64⟩ inv, rfl, ?_⟩
  have hpinv_val : (UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) inv).val =
      (2 ^ 64 - inv.val) % 2 ^ 64 := by
    rw [UScalar.wrapping_sub_val_eq]
    simp only [UScalar.size_UScalarTyU64, U64.size_eq]
    show (0 + (18446744073709551616 - inv.val)) % 18446744073709551616 =
         (2 ^ 64 - inv.val) % 2 ^ 64
    norm_num
  rw [hpinv_val]
  -- From P * inv % 2^64 = 1, derive (2^64 - inv) * P % 2^64 = 2^64 - 1
  have hinv_pos : 0 < inv.val := by
    by_contra h; push_neg at h
    simp [show inv.val = 0 from by omega] at hinv_mod
  have hinv_lt : inv.val < 2 ^ 64 := inv.hBounds
  rw [Nat.mod_eq_of_lt (by omega : 2 ^ 64 - inv.val < 2 ^ 64)]
  -- inv * P ≡ 1 (mod 2^64), express as inv * P = q * 2^64 + 1
  have hinv_comm : inv.val * P.val % 2 ^ 64 = 1 := by rwa [Nat.mul_comm] at hinv_mod
  set q := inv.val * P.val / 2 ^ 64
  have hqM : inv.val * P.val = q * 2 ^ 64 + 1 := by
    have := Nat.div_add_mod (inv.val * P.val) (2 ^ 64)
    omega
  -- q < P (since inv < 2^64 and inv * P = q * 2^64 + 1)
  have hq_lt_P : q < P.val := by
    by_contra h_ge; push_neg at h_ge
    have : P.val * 2 ^ 64 ≤ P.val * inv.val := by nlinarith [Nat.mul_comm inv.val P.val]
    have := Nat.le_of_mul_le_mul_left this (by linarith [hP.2.1])
    omega
  -- Key identity: (2^64 - inv) * P + 1 = 2^64 * (P - q)
  -- This directly gives (2^64 - inv) * P % 2^64 = 2^64 - 1
  suffices hkey : (2 ^ 64 - inv.val) * P.val + 1 = 2 ^ 64 * (P.val - q) by
    have hdvd : ((2 ^ 64 - inv.val) * P.val + 1) % 2 ^ 64 = 0 := by
      rw [hkey, Nat.mul_mod_right]
    omega
  have h1 : (2 ^ 64 - inv.val) * P.val = 2 ^ 64 * P.val - inv.val * P.val :=
    Nat.sub_mul _ _ _
  rw [h1, hqM]
  have hle : q * 2 ^ 64 + 1 ≤ 2 ^ 64 * P.val := by nlinarith
  omega

/-! ## Conditional subtraction value preservation -/

/-- The branchless conditional subtraction preserves the value mod P.
    Given x < 2P, cond_sub(x, P) ≡ x (mod P). -/
private theorem cond_sub_mod_eq (x P : Std.U64) (hx : x.val < 2 * P.val) (hP : 0 < P.val) :
    let result : Std.U64 := ⟨x.bv - P.bv⟩
    let borrow : Bool := decide (x.val < P.val)
    let i : Std.U64 := UScalar.cast_fromBool .U64 borrow
    let neg_i : Std.U64 := UScalar.wrapping_sub ⟨0#64⟩ i
    let correction : Std.U64 := neg_i &&& P
    (UScalar.wrapping_add result correction).val % P.val = x.val % P.val := by
  simp only
  by_cases h : x.val < P.val
  · -- borrow = true, correction = P, wrapping_add restores x
    simp only [h, decide_true]
    have : UScalar.cast_fromBool .U64 true = (⟨1#64⟩ : Std.U64) := by native_decide
    rw [this]
    have : UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) (⟨1#64⟩ : Std.U64) =
           ⟨BitVec.allOnes 64⟩ := by native_decide
    rw [this]
    have : ((⟨BitVec.allOnes 64⟩ : Std.U64) &&& P) = P := by
      show (⟨BitVec.allOnes 64 &&& P.bv⟩ : UScalar .U64) = P
      congr 1; exact FpProgress.bv_allOnes_and P.bv
    rw [this]
    suffices (UScalar.wrapping_add (⟨x.bv - P.bv⟩ : Std.U64) P).val = x.val by rw [this]
    show (UScalar.wrapping_add (⟨x.bv - P.bv⟩ : Std.U64) P).bv.toNat = x.bv.toNat
    congr 1; change (x.bv - P.bv) + P.bv = x.bv; bv_omega
  · -- borrow = false, correction = 0, result = x - P
    push_neg at h
    simp only [show ¬(x.val < P.val) from not_lt.mpr h, decide_false]
    have : UScalar.cast_fromBool .U64 false = (⟨0#64⟩ : Std.U64) := by native_decide
    rw [this]
    have : UScalar.wrapping_sub (⟨0#64⟩ : Std.U64) (⟨0#64⟩ : Std.U64) = (⟨0#64⟩ : Std.U64) := by
      native_decide
    rw [this]
    have : ((⟨0#64⟩ : Std.U64) &&& P) = (⟨0#64⟩ : Std.U64) := by
      show (⟨(0 : BitVec 64) &&& P.bv⟩ : UScalar .U64) = ⟨0#64⟩
      congr 1; exact FpProgress.bv_zero_and P.bv
    rw [this, FpProgress.wrapping_add_zero_val, FpProgress.bv_sub_toNat x P h]
    conv_rhs => rw [show x.val = (x.val - P.val) + P.val from by omega]
    rw [Nat.add_mod_right]

/-! ## REDC value specification -/

/-- REDC computes t · R⁻¹ mod P, expressed as: r · R ≡ t (mod P).
    This is the fundamental correctness property of Montgomery reduction.
    Proved from `p_inv_value_spec` by tracing through the REDC computation. -/
theorem redc_value_spec {P : Std.U64} {t : Std.U128}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (ht : t.val < P.val * 2 ^ 64) :
    ∃ r, gfp.montgomery.redc P t = ok r ∧
      r.val < P.val ∧ r.val * 2 ^ 64 % P.val = t.val % P.val := by
  obtain ⟨pinv, hpinv_eq, hpinv_val⟩ := p_inv_value_spec hP hP2
  have hP_pos : 0 < P.val := by linarith [hP.2.1]
  -- Get P_INV equation for compute_p_inv
  have hpinv_eq' : gfp.montgomery.compute_p_inv P = ok pinv := by
    simp only [gfp.montgomery.MontConsts.P_INV] at hpinv_eq; exact hpinv_eq
  -- Comprehensive WP spec: trace through REDC with value tracking
  have hspec : gfp.montgomery.redc P t ⦃ r =>
      r.val < P.val ∧ r.val * 2 ^ 64 % P.val = t.val % P.val ⦄ := by
    unfold gfp.montgomery.redc
    step as ⟨t_lo, ht_lo⟩       -- cast U64 t
    -- P_INV: substitute ok pinv and simplify bind, keeping spec wrapper
    simp only [gfp.montgomery.MontConsts.P_INV, hpinv_eq', bind_ok]
    -- Now pinv is substituted; remaining computation uses pinv
    step as ⟨m, hm⟩             -- wrapping_mul t_lo pinv
    step as ⟨i1, hi1⟩           -- cast U128 m
    step as ⟨i2, hi2⟩           -- cast U128 P
    step as ⟨mp, hmp⟩           -- checked U128 mul: i1 * i2
    step as ⟨i3, hi3⟩           -- checked U128 add: t + mp
    step as ⟨i4, hi4⟩           -- i3 >>> 64
    step as ⟨u, hu⟩             -- cast U64 i4
    -- Establish intermediate value equalities
    have h_i1_val : i1.val = m.val := by rw [hi1]; exact U64.cast_U128_val_eq m
    have h_i2_val : i2.val = P.val := by rw [hi2]; exact U64.cast_U128_val_eq P
    have hmp_val : mp.val = m.val * P.val := by rw [hmp, h_i1_val, h_i2_val]
    have hi3_val : i3.val = t.val + m.val * P.val := by rw [hi3, hmp_val]
    -- Bounds for conditional subtraction
    have hmp_lt : mp.val < 2^64 * P.val := by
      rw [hmp_val]; exact Nat.mul_lt_mul_of_pos_right m.hBounds hP_pos
    have hi3_lt : i3.val < 2 * P.val * 2^64 := by rw [hi3_val]; omega
    have hi4_lt : i4.val < 2 * P.val := by
      rw [hi4, Nat.shiftRight_eq_div_pow]
      exact Nat.div_lt_of_lt_mul (by ring_nf; linarith)
    have hu_val_eq : u.val = i4.val := by
      rw [hu]; exact UScalar.cast_val_mod_pow_of_inBounds_eq .U64 i4 (by
        have := hP.2.2; scalar_tac)
    have hu_lt_2P : u.val < 2 * P.val := by rw [hu_val_eq]; exact hi4_lt
    -- New Aeneas Std (0f99a049): `overflowing_sub` is pure; rewrite it to the explicit
    -- `(⟨u.bv - P.bv⟩, decide (u.val < P.val))`, fold the `lift`, then `change` exposes
    -- the let-free form and `step` the `wrapping_neg` to match the cond_sub pattern.
    rw [FpProgress.overflowing_sub_val]
    simp only [lift, bind_ok]
    change spec (do
        let i5 ← core.num.U64.wrapping_neg
          (UScalar.cast_fromBool .U64 (decide (u.val < P.val)))
        ok (core.num.U64.wrapping_add (⟨u.bv - P.bv⟩ : Std.U64) (i5 &&& P))) _
    step as ⟨neg_i, hneg_i⟩
    rw [hneg_i]
    constructor
    · -- Part 1: bounds
      exact FpProgress.cond_sub_val u P hu_lt_2P
    · -- Part 2: value equation
      -- Step A: divisibility — (t + m*P) is divisible by 2^64
      have ht_lo_val : t_lo.val = t.val % 2 ^ 64 := by
        rw [ht_lo]; exact UScalar.cast_val_eq .U64 t
      have hm_val : m.val = (t_lo.val * pinv.val) % 2 ^ 64 := by
        rw [hm]
        have h := core.num.U64.wrapping_mul_val_eq t_lo pinv
        simp only [UScalar.size_UScalarTyU64, U64.size_eq] at h
        convert h using 1
      have h_mP_mod : (m.val * P.val) % 2 ^ 64 =
          (t_lo.val * pinv.val * P.val) % 2 ^ 64 := by
        rw [hm_val]; exact mod_mul_left (t_lo.val * pinv.val) P.val (2 ^ 64)
      have hdiv : i3.val % 2 ^ 64 = 0 := by
        rw [hi3_val, Nat.add_mod, ← ht_lo_val, h_mP_mod]
        -- Goal: (↑t_lo + (↑t_lo * ↑pinv * ↑P) % 2^64) % 2^64 = 0
        -- Reduce (a + b%n) % n to (a + b) % n
        rw [Nat.add_mod t_lo.val, Nat.mod_mod_of_dvd _ (dvd_refl _), ← Nat.add_mod]
        -- Goal: (↑t_lo + ↑t_lo * ↑pinv * ↑P) % 2^64 = 0
        have h_ring : t_lo.val + t_lo.val * pinv.val * P.val =
            t_lo.val * (pinv.val * P.val + 1) := by ring
        rw [h_ring, Nat.mul_mod]
        have h_pinv_p1 : (pinv.val * P.val + 1) % 2 ^ 64 = 0 := by
          rw [Nat.add_mod, hpinv_val]; norm_num
        rw [h_pinv_p1, Nat.mul_zero, Nat.zero_mod]
      -- Step B: u * 2^64 = i3 (exact division)
      have hu_mul_R : u.val * 2 ^ 64 = i3.val := by
        rw [hu_val_eq, hi4, Nat.shiftRight_eq_div_pow]
        exact Nat.div_mul_cancel (Nat.dvd_of_mod_eq_zero hdiv)
      -- Step C: i3 ≡ t (mod P), since i3 = t + m*P
      have hi3_mod_P : i3.val % P.val = t.val % P.val := by
        rw [hi3_val, Nat.add_mod, Nat.mul_comm m.val P.val, Nat.mul_mod_right,
            Nat.add_zero, Nat.mod_mod_of_dvd _ (dvd_refl P.val)]
      -- Step D: conditional sub preserves mod P
      have hfinal_mod := cond_sub_mod_eq u P hu_lt_2P hP_pos
      dsimp only at hfinal_mod
      -- Chain: final * R % P = u * R % P = i3 % P = t % P
      simp only [core.num.U64.wrapping_add]
      conv_lhs => rw [Nat.mul_mod, hfinal_mod, ← Nat.mul_mod]
      rw [hu_mul_R, hi3_mod_P]
  exact result_spec_exists hspec

/-! ## from_mont value specification -/

/-- from_mont unfolds to redc (cast U128 a) -/
private theorem from_mont_unfold (P a : Std.U64) :
    gfp.montgomery.from_mont P a = gfp.montgomery.redc P (UScalar.cast .U128 a) := by
  simp only [gfp.montgomery.from_mont, Std.lift, bind_ok]

/-- from_mont satisfies: result · R ≡ input (mod P) -/
theorem from_mont_value {P : Std.U64} {a : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (ha : a.val < P.val) :
    ∃ r, gfp.montgomery.from_mont P a = ok r ∧
      r.val < P.val ∧ r.val * 2 ^ 64 % P.val = a.val := by
  have hcast : (UScalar.cast .U128 a : Std.U128).val = a.val := U64.cast_U128_val_eq a
  have hbound : (UScalar.cast .U128 a : Std.U128).val < P.val * 2 ^ 64 := by
    rw [hcast]; nlinarith [hP.2.1]
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := redc_value_spec hP hP2 hbound
  refine ⟨r, ?_, hr_lt, ?_⟩
  · rw [from_mont_unfold]; exact hr_eq
  · rw [hr_val, hcast, Nat.mod_eq_of_lt ha]

/-! ## to_mont value specification -/

/-- to_mont satisfies: result ≡ a · R (mod P), expressed as
    result · R ≡ a · R² (mod P) -/
theorem to_mont_value {P : Std.U64} {a : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (ha : a.val < P.val) :
    ∃ m, gfp.montgomery.to_mont P a = ok m ∧
      m.val < P.val ∧
      m.val * 2 ^ 64 % P.val = a.val * ((2 ^ 64) ^ 2 % P.val) % P.val := by
  -- Get R2_MOD_P value
  obtain ⟨r2, hr2_eq, hr2_val⟩ := r2_mod_p_value hP
  have hP_pos : 0 < P.val := by linarith [hP.2.1]
  have hr2_lt : r2.val < P.val := by rw [hr2_val]; exact Nat.mod_lt _ hP_pos
  -- Cast values
  have ha128 : (UScalar.cast .U128 a : Std.U128).val = a.val := U64.cast_U128_val_eq a
  have hr2_128 : (UScalar.cast .U128 r2 : Std.U128).val = r2.val := U64.cast_U128_val_eq r2
  -- Product bound for REDC
  have hprod_bound : a.val * r2.val < P.val * 2 ^ 64 := by
    calc a.val * r2.val < P.val * P.val := Nat.mul_lt_mul_of_lt_of_lt ha hr2_lt
      _ ≤ P.val * 2 ^ 63 := Nat.mul_le_mul_left _ hP.2.2
      _ < P.val * 2 ^ 64 := by linarith [hP.2.1]
  -- Unfold to_mont and simplify the monadic chain
  unfold gfp.montgomery.to_mont
  simp only [lift, bind_ok, hr2_eq]
  -- Goal: ∃ m, (cast a * cast r2) >>= redc P ⦃ ... ⦄
  apply result_spec_exists
  step as ⟨prod, hprod⟩  -- checked U128 mul: cast a * cast r2
  -- REDC step
  have hprod_val : prod.val = a.val * r2.val := by rw [hprod, ha128, hr2_128]
  have hprod_lt : prod.val < P.val * 2 ^ 64 := by rw [hprod_val]; exact hprod_bound
  obtain ⟨m, hm_eq, hm_lt, hm_val⟩ := redc_value_spec hP hP2 hprod_lt
  simp only [hm_eq, bind_ok, spec_ok]
  exact ⟨hm_lt, by rw [hm_val, hprod_val, hr2_val]⟩

/-! ## Montgomery roundtrip -/

/-- **Flagship theorem**: The Rust Montgomery conversion roundtrips correctly.

    For any valid prime P > 2 and any value a < P, converting to Montgomery
    form and back yields the original value. This is proved about the
    *actual extracted Rust code*, not a mathematical model.

    ```rust
    let m = to_mont(P, a);
    let r = from_mont(P, m);
    assert_eq!(r, a);
    ```

    **Proof structure**: from the REDC value spec (r · R ≡ t mod P):
    - to_mont(a): m · R ≡ a · R²   (mod P)
    - from_mont(m): r · R ≡ m       (mod P)
    - Chain: r · R² ≡ a · R²        (mod P)
    - Cancel R² (coprime to P): r ≡ a (mod P)
    - Both < P, so r = a.
-/
theorem montgomery_roundtrip {P : Std.U64} {a : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (ha : a.val < P.val) :
    ∃ r, (do
      let m ← gfp.montgomery.to_mont P a
      gfp.montgomery.from_mont P m) = ok r ∧ r.val = a.val := by
  -- Step 1: to_mont succeeds with value spec
  obtain ⟨m, hm_eq, hm_lt, hm_val⟩ := to_mont_value hP hP2 ha
  -- Step 2: from_mont succeeds with value spec
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := from_mont_value hP hP2 hm_lt
  refine ⟨r, ?_, ?_⟩
  · -- Monadic chaining
    simp only [hm_eq, bind_ok]; exact hr_eq
  · -- Value: r = a
    -- hr_val: r * R % P = m (since m < P)
    -- hm_val: m * R % P = a * R² mod P % P
    -- Chain: r * R * R % P = m * R % P = a * R² mod P % P
    have h1 : r.val * 2 ^ 64 * 2 ^ 64 % P.val = m.val * 2 ^ 64 % P.val := by
      conv_lhs => rw [Nat.mul_mod (r.val * 2 ^ 64) (2 ^ 64) P.val, hr_val]
      exact mul_mod_mod_right m.val (2 ^ 64) P.val
    -- r * R² % P = a * R² % P
    have h2 : r.val * (2 ^ 64) ^ 2 % P.val = a.val * (2 ^ 64) ^ 2 % P.val := by
      have : r.val * (2 ^ 64) ^ 2 = r.val * 2 ^ 64 * 2 ^ 64 := by ring
      rw [this, h1, hm_val]
      exact mul_mod_mod_right a.val ((2 ^ 64) ^ 2) P.val
    -- Cancel R² using coprimality
    have hcop : Nat.Coprime ((2 ^ 64) ^ 2) P.val := by
      change Nat.Coprime (MontArith.R ^ 2) P.val
      exact (MontArith.R_coprime_P hP hP2).pow_left 2
    have h3 : Nat.ModEq P.val r.val a.val :=
      Nat.ModEq.cancel_right_of_coprime hcop.symm h2
    rwa [Nat.ModEq, Nat.mod_eq_of_lt hr_lt, Nat.mod_eq_of_lt ha] at h3

/-! ## Fp.new / Fp.value roundtrip -/

/-- `gfp.Fp.value` mode reduction: in specialized-storage mode it returns the
    stored word; in Montgomery mode it is `from_mont P` of the stored word. -/
private theorem fp_value_mode {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (hx : x.1.val < P.val) :
    (gfp.use_specialized_storage P = ok true ∧ gfp.Fp.value d x = ok x.1)
    ∨ (gfp.use_specialized_storage P = ok false ∧
        gfp.Fp.value d x = gfp.montgomery.from_mont P x.1) := by
  have hP_ne2 : ¬(P = 2#u64) := fun h => hP2 (congrArg UScalar.val h ▸ rfl)
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  by_cases hspec : b_spec = true
  · subst hspec
    refine Or.inl ⟨hb_spec, ?_⟩
    unfold gfp.Fp.value
    simp only [gfp.Fp.uncurry_fst, hP_ne2, ite_false, hb_spec, bind_ok, if_true]
  · have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf
    refine Or.inr ⟨hb_spec, ?_⟩
    unfold gfp.Fp.value
    simp only [gfp.Fp.uncurry_fst, hP_ne2, ite_false, hb_spec, bind_ok, Bool.false_eq_true,
               if_false]

/-- In specialized-storage mode `value` returns the stored word. -/
private theorem fp_value_specialized {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (hx : x.1.val < P.val)
    (hb : gfp.use_specialized_storage P = ok true) :
    gfp.Fp.value d x = ok x.1 := by
  rcases fp_value_mode d hP hP2 hx with ⟨_, h⟩ | ⟨hb', _⟩
  · exact h
  · exact absurd (Result.ok_injective (hb.symm.trans hb')) (by decide)

/-- In Montgomery-storage mode `value` is `from_mont P` of the stored word. -/
private theorem fp_value_montgomery {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (hx : x.1.val < P.val)
    (hb : gfp.use_specialized_storage P = ok false) :
    gfp.Fp.value d x = gfp.montgomery.from_mont P x.1 := by
  rcases fp_value_mode d hP hP2 hx with ⟨hb', _⟩ | ⟨_, h⟩
  · exact absurd (Result.ok_injective (hb.symm.trans hb')) (by decide)
  · exact h

/-- Constructing an Fp value and reading it back gives the reduced input.
    Works for both specialized and Montgomery storage modes. -/
theorem fp_new_value_roundtrip {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M)
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (v : Std.U64) :
    ∃ r, (do
      let x ← gfp.Fp.new P d v
      gfp.Fp.value d x) = ok r ∧ r.val = v.val % P.val := by
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  have hP_ne2 : ¬(P = 2#u64) := fun h => hP2 (congrArg UScalar.val h ▸ rfl)
  -- Step 1: compute x = Fp.new P d v and its structure
  obtain ⟨_, hval_eq⟩ := result_spec_exists (FpVal.validated_progress d hP)
  have hmod_spec : v % P ⦃ r => r.val = v.val % P.val ⦄ := by
    step as ⟨r, hr⟩; exact hr
  obtain ⟨reduced, hred_eq, hred_val⟩ := result_spec_exists hmod_spec
  have hred_lt : reduced.val < P.val := by rw [hred_val]; exact Nat.mod_lt _ hP_pos
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  -- Step 2: case split on storage mode
  by_cases hspec : b_spec = true
  · -- Specialized storage: Fp.new packs reduced, Fp.value returns it
    subst hspec
    have hfp_new : gfp.Fp.new P d v = ok (gfp.Fp.ofWord reduced) := by
      unfold gfp.Fp.new
      simp only [hval_eq, bind_ok, hred_eq, hP_ne2, ite_false, hb_spec, ite_true]
      exact congrArg ok (gfp.Fp.ext (gfp.Fp.ofWord_fst reduced).symm)
    have hx : (gfp.Fp.ofWord (M := M) (P := P) reduced).1.val < P.val := by
      rw [gfp.Fp.ofWord_fst]; exact hred_lt
    have hfp_val := fp_value_specialized d hP hP2 hx hb_spec
    rw [gfp.Fp.ofWord_fst] at hfp_val
    exact ⟨reduced, by rw [hfp_new, bind_ok, hfp_val], hred_val⟩
  · -- Montgomery storage: Fp.new packs to_mont, Fp.value applies from_mont
    have hb_false : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hb_false
    obtain ⟨m, hm_eq, hm_lt, _⟩ := to_mont_value hP hP2 hred_lt
    have hfp_new : gfp.Fp.new P d v = ok (gfp.Fp.ofWord m) := by
      unfold gfp.Fp.new
      simp only [hval_eq, bind_ok, hred_eq, hP_ne2, ite_false, hb_spec]
      rw [if_neg (by decide), hm_eq, bind_ok]
      exact congrArg ok (gfp.Fp.ext (gfp.Fp.ofWord_fst m).symm)
    have hx : (gfp.Fp.ofWord (M := M) (P := P) m).1.val < P.val := by
      rw [gfp.Fp.ofWord_fst]; exact hm_lt
    have hfp_val := fp_value_montgomery d hP hP2 hx hb_spec
    rw [gfp.Fp.ofWord_fst] at hfp_val
    -- montgomery_roundtrip: from_mont(to_mont(reduced)).val = reduced.val
    obtain ⟨r, hr_eq, hr_val⟩ := montgomery_roundtrip hP hP2 hred_lt
    simp only [hm_eq, bind_ok] at hr_eq
    exact ⟨r, by rw [hfp_new, bind_ok, hfp_val, hr_eq],
           by rw [hr_val, hred_val]⟩
/-- mont_add preserves value modulo P: result ≡ a + b (mod P). -/
private theorem mont_add_value_spec {P : Std.U64} {a b : Std.U64}
    (hP : ValidPrime P) (ha : a.val < P.val) (hb : b.val < P.val) :
    ∃ r, gfp.montgomery.mont_add P a b = ok r ∧
      r.val < P.val ∧ r.val % P.val = (a.val + b.val) % P.val := by
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  have hspec : gfp.montgomery.mont_add P a b ⦃ r =>
      r.val < P.val ∧ r.val % P.val = (a.val + b.val) % P.val ⦄ := by
    unfold gfp.montgomery.mont_add
    step as ⟨sum, hsum⟩
    have hsum_lt : sum.val < 2 * P.val := by omega
    -- New Aeneas Std (0f99a049): `overflowing_sub` is pure; rewrite it to the explicit
    -- `(⟨sum.bv - P.bv⟩, decide (sum.val < P.val))`, fold the `lift`, `change` to the
    -- let-free form, and `step` the `wrapping_neg` to match the cond_sub pattern.
    rw [FpProgress.overflowing_sub_val]
    simp only [lift, bind_ok]
    change spec (do
        let i ← core.num.U64.wrapping_neg
          (UScalar.cast_fromBool .U64 (decide (sum.val < P.val)))
        ok (core.num.U64.wrapping_add (⟨sum.bv - P.bv⟩ : Std.U64) (i &&& P))) _
    step as ⟨neg_i, hneg_i⟩
    rw [hneg_i]
    constructor
    · exact FpProgress.cond_sub_val sum P hsum_lt
    · have hfinal_mod := cond_sub_mod_eq sum P hsum_lt hP_pos
      dsimp only at hfinal_mod
      simp only [core.num.U64.wrapping_add]
      rw [hfinal_mod, hsum]
  exact result_spec_exists hspec

/-- Addition in Fp matches modular addition of canonical values.
    Requires Montgomery storage (non-specialized primes, P > 2). -/
theorem fp_add_correct {P : Std.U64} {a b : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (ha : a.val < P.val) (hb : b.val < P.val) :
    ∃ r, (do
      let sum ← gfp.montgomery.mont_add P a b
      gfp.montgomery.from_mont P sum) = ok r ∧
    ∃ va vb, gfp.montgomery.from_mont P a = ok va ∧
             gfp.montgomery.from_mont P b = ok vb ∧
             r.val = (va.val + vb.val) % P.val := by
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  -- Get from_mont values for a and b
  obtain ⟨va, hva_eq, hva_lt, hva_val⟩ := from_mont_value hP hP2 ha
  obtain ⟨vb, hvb_eq, hvb_lt, hvb_val⟩ := from_mont_value hP hP2 hb
  -- Get mont_add result with value spec
  obtain ⟨sum, hsum_eq, hsum_lt, hsum_mod⟩ := mont_add_value_spec hP ha hb
  -- Get from_mont of sum
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := from_mont_value hP hP2 hsum_lt
  refine ⟨r, ?_, va, vb, hva_eq, hvb_eq, ?_⟩
  · simp only [hsum_eq, bind_ok]; exact hr_eq
  · -- r·R % P = sum.val = (a + b) % P
    -- va·R % P = a.val, vb·R % P = b.val
    -- Need: r.val = (va.val + vb.val) % P.val
    -- We have: r.val * R % P = sum.val, sum.val % P = (a.val + b.val) % P
    -- Also: va.val * R % P = a.val, vb.val * R % P = b.val
    -- So (va.val + vb.val) * R % P = (a.val + b.val) % P = sum.val % P = sum.val (since sum < P)
    -- Then r.val * R % P = sum.val and (va.val + vb.val) * R % P = sum.val % P
    -- Wait: sum.val = (a.val + b.val) % P already (from hsum_mod, since sum < P)
    have hsum_val : sum.val = (a.val + b.val) % P.val := by
      have := Nat.mod_eq_of_lt hsum_lt
      omega
    -- (va + vb) * R ≡ a + b ≡ sum (mod P)
    have hrhs : (va.val + vb.val) * 2 ^ 64 % P.val = sum.val := by
      have h1 : va.val * 2 ^ 64 % P.val = a.val := hva_val
      have h2 : vb.val * 2 ^ 64 % P.val = b.val := hvb_val
      have h3 : (a.val + b.val) % P.val = sum.val := by rw [← hsum_val]
      calc (va.val + vb.val) * 2 ^ 64 % P.val
          = (va.val * 2 ^ 64 + vb.val * 2 ^ 64) % P.val := by ring_nf
        _ = (va.val * 2 ^ 64 % P.val + vb.val * 2 ^ 64 % P.val) % P.val := by rw [Nat.add_mod]
        _ = (a.val + b.val) % P.val := by rw [h1, h2]
        _ = sum.val := h3
    -- r * R ≡ sum (mod P): hr_val says r.val * R % P = sum.val (since sum.val < P)
    -- Both give * R ≡ sum (mod P): cancel R
    have hcop : Nat.Coprime (2 ^ 64) P.val := MontArith.R_coprime_P hP hP2
    have h_lhs : r.val * 2 ^ 64 % P.val = (va.val + vb.val) * 2 ^ 64 % P.val := by
      rw [hr_val, hrhs]
    have hmod : Nat.ModEq P.val r.val (va.val + vb.val) :=
      Nat.ModEq.cancel_right_of_coprime hcop.symm h_lhs
    rw [Nat.ModEq, Nat.mod_eq_of_lt hr_lt] at hmod
    exact hmod
/-- **fp_add_op_correct**: the extracted `Add::add` on bounded operands
    returns a bounded result whose decoded value is the sum of the decoded
    operands modulo P, in both storage modes. -/
theorem fp_add_op_correct {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x y : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hx : x.1.val < P.val) (hy : y.1.val < P.val) :
    ∃ z, gfp.Fp.Insts.CoreOpsArithAddFpFp.add d x y = ok z ∧ z.1.val < P.val ∧
      ∃ c a b, gfp.Fp.value d z = ok c ∧
        gfp.Fp.value d x = ok a ∧
        gfp.Fp.value d y = ok b ∧
        c.val = (a.val + b.val) % P.val := by
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  -- `canonical_add` has the extracted word body of `mont_add`.
  have hcanon : gfp.specialized.canonical_add P x.1 y.1 =
      gfp.montgomery.mont_add P x.1 y.1 := by
    unfold gfp.specialized.canonical_add gfp.montgomery.mont_add; rfl
  obtain ⟨s, hs_eq, hs_lt, hs_mod⟩ := mont_add_value_spec hP hx hy
  have hadd : gfp.Fp.Insts.CoreOpsArithAddFpFp.add d x y = ok (gfp.Fp.ofWord s) := by
    unfold gfp.Fp.Insts.CoreOpsArithAddFpFp.add
    simp only [gfp.Fp.uncurry_fst, hb_spec, bind_ok]
    split
    · rw [hcanon, hs_eq, bind_ok]
      exact congrArg ok (gfp.Fp.ext (gfp.Fp.ofWord_fst s).symm)
    · rw [hs_eq, bind_ok]
      exact congrArg ok (gfp.Fp.ext (gfp.Fp.ofWord_fst s).symm)
  have hz : (gfp.Fp.ofWord (M := M) (P := P) s).1.val < P.val := by
    rw [gfp.Fp.ofWord_fst]; exact hs_lt
  refine ⟨_, hadd, hz, ?_⟩
  by_cases hspec : b_spec = true
  · -- Specialized storage: value is the stored word
    subst hspec
    have hvz := fp_value_specialized d hP hP2 hz hb_spec
    rw [gfp.Fp.ofWord_fst] at hvz
    refine ⟨s, x.1, y.1, hvz, fp_value_specialized d hP hP2 hx hb_spec,
      fp_value_specialized d hP hP2 hy hb_spec, ?_⟩
    rw [← hs_mod, Nat.mod_eq_of_lt hs_lt]
  · -- Montgomery storage: value is from_mont of the stored word
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf
    have hvz := fp_value_montgomery d hP hP2 hz hb_spec
    rw [gfp.Fp.ofWord_fst] at hvz
    obtain ⟨r, hr_eq, va, vb, hva_eq, hvb_eq, hr_val⟩ := fp_add_correct hP hP2 hx hy
    rw [hs_eq, bind_ok] at hr_eq
    refine ⟨r, va, vb, by rw [hvz, hr_eq], ?_, ?_, hr_val⟩
    · rw [fp_value_montgomery d hP hP2 hx hb_spec]; exact hva_eq
    · rw [fp_value_montgomery d hP hP2 hy hb_spec]; exact hvb_eq

/-- The Fp mul function, in storage-aware `value` form: it succeeds with a
    canonical result `< P`, and reading it back via `gfp.Fp.value` matches
    the modular product of the operands' `value`s. Holds for ALL valid
    primes (specialized OR Montgomery storage). -/
private theorem mul_value_spec {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x y : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hx : x.1.val < P.val) (hy : y.1.val < P.val) :
    ∃ z, gfp.Fp.Insts.CoreOpsArithMulFpFp.mul d x y = ok z ∧
      z.1.val < P.val ∧
      ∃ c a b,
        gfp.Fp.value d z = ok c ∧
        gfp.Fp.value d x = ok a ∧
        gfp.Fp.value d y = ok b ∧
        c.val = (a.val * b.val) % P.val := by
  have hP_ne2 : ¬(P = 2#u64) := fun h => hP2 (congrArg UScalar.val h ▸ rfl)
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  by_cases hspec : b_spec = true
  · -- Specialized mode: mul = specialized_mul, value = stored word
    subst hspec
    obtain ⟨prod, hprod_eq, hprod_lt, hprod_val⟩ :=
      Specialized.specialized_mul_correct hP hx hy
    have hmul : gfp.Fp.Insts.CoreOpsArithMulFpFp.mul d x y = ok (gfp.Fp.ofWord prod) := by
      unfold gfp.Fp.Insts.CoreOpsArithMulFpFp.mul
      simp only [gfp.Fp.uncurry_fst, hP_ne2, ite_false, hb_spec, bind_ok, if_true, hprod_eq]
      exact congrArg ok (gfp.Fp.ext (gfp.Fp.ofWord_fst prod).symm)
    have hz : (gfp.Fp.ofWord (M := M) (P := P) prod).1.val < P.val := by
      rw [gfp.Fp.ofWord_fst]; exact hprod_lt
    have hvz := fp_value_specialized d hP hP2 hz hb_spec
    rw [gfp.Fp.ofWord_fst] at hvz
    exact ⟨_, hmul, hz, prod, x.1, y.1, hvz, fp_value_specialized d hP hP2 hx hb_spec,
      fp_value_specialized d hP hP2 hy hb_spec, hprod_val⟩
  · -- Montgomery mode: mul = redc(a*b), value = from_mont
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf
    -- mul x y = ok z with z·R ≡ x·y (mod P)
    have hmul_spec : gfp.Fp.Insts.CoreOpsArithMulFpFp.mul d x y
        ⦃ z => z.1.val < P.val ∧
          z.1.val * 2 ^ 64 % P.val = (x.1.val * y.1.val) % P.val ⦄ := by
      unfold gfp.Fp.Insts.CoreOpsArithMulFpFp.mul
      simp only [gfp.Fp.uncurry_fst, hP_ne2, ite_false, hb_spec, bind_ok, Bool.false_eq_true,
                 if_false]
      step as ⟨i, hi⟩
      step as ⟨i1, hi1⟩
      step as ⟨i2, hi2⟩
      have hi_val : i.val = x.1.val := by rw [hi]; exact U64.cast_U128_val_eq x.1
      have hi1_val : i1.val = y.1.val := by rw [hi1]; exact U64.cast_U128_val_eq y.1
      have hi2_val : i2.val = x.1.val * y.1.val := by rw [hi2, hi_val, hi1_val]
      have hbound : i2.val < P.val * 2 ^ 64 :=
        FpProgress.redc_precond hP hx hy hi2_val
      obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := redc_value_spec hP hP2 hbound
      rw [hr_eq, bind_ok]
      exact (spec_ok _).mpr ⟨hr_lt, hr_val.trans (by rw [hi2_val])⟩
    obtain ⟨prod, hprod_eq, hprod_lt, hprod_val⟩ := result_spec_exists hmul_spec
    -- value x/y/prod = from_mont (Montgomery mode)
    obtain ⟨va, hva_eq, hva_lt, hva_val⟩ := from_mont_value hP hP2 hx
    obtain ⟨vb, hvb_eq, hvb_lt, hvb_val⟩ := from_mont_value hP hP2 hy
    obtain ⟨vr, hvr_eq, hvr_lt, hvr_val⟩ := from_mont_value hP hP2 hprod_lt
    refine ⟨prod, hprod_eq, hprod_lt, vr, va, vb, ?_, ?_, ?_, ?_⟩
    · rw [fp_value_montgomery d hP hP2 hprod_lt hb_spec]; exact hvr_eq
    · rw [fp_value_montgomery d hP hP2 hx hb_spec]; exact hva_eq
    · rw [fp_value_montgomery d hP hP2 hy hb_spec]; exact hvb_eq
    · -- vr·R² ≡ prod·R ≡ x·y ≡ va·vb·R² ⇒ vr ≡ va·vb (mod P)
      have h1 : vr.val * 2 ^ 64 * 2 ^ 64 % P.val = prod.1.val * 2 ^ 64 % P.val := by
        conv_lhs => rw [Nat.mul_mod (vr.val * 2 ^ 64) (2 ^ 64) P.val, hvr_val]
        exact mul_mod_mod_right prod.1.val (2 ^ 64) P.val
      have h2 : vr.val * (2 ^ 64) ^ 2 % P.val = (x.1.val * y.1.val) % P.val := by
        have : vr.val * (2 ^ 64) ^ 2 = vr.val * 2 ^ 64 * 2 ^ 64 := by ring
        rw [this, h1, hprod_val]
      have h3 : (va.val * vb.val) * (2 ^ 64) ^ 2 % P.val =
          (x.1.val * y.1.val) % P.val := by
        have : (va.val * vb.val) * (2 ^ 64) ^ 2 =
            (va.val * 2 ^ 64) * (vb.val * 2 ^ 64) := by ring
        rw [this, Nat.mul_mod, hva_val, hvb_val]
      have h4 : vr.val * (2 ^ 64) ^ 2 % P.val =
          (va.val * vb.val) * (2 ^ 64) ^ 2 % P.val := by rw [h2, h3]
      have hcop : Nat.Coprime ((2 ^ 64) ^ 2) P.val := by
        change Nat.Coprime (MontArith.R ^ 2) P.val
        exact (MontArith.R_coprime_P hP hP2).pow_left 2
      have h5 : Nat.ModEq P.val vr.val (va.val * vb.val) :=
        Nat.ModEq.cancel_right_of_coprime hcop.symm h4
      rwa [Nat.ModEq, Nat.mod_eq_of_lt hvr_lt] at h5

/-- Multiplication in Fp matches modular multiplication of the operands'
    storage-aware `value`s. Holds for ALL valid primes (specialized or
    Montgomery storage); no `use_specialized_storage` hypothesis. -/
theorem fp_mul_correct {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x y : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hx : x.1.val < P.val) (hy : y.1.val < P.val) :
    ∃ c, (do
      let z ← gfp.Fp.Insts.CoreOpsArithMulFpFp.mul d x y
      gfp.Fp.value d z) = ok c ∧
    ∃ a b, gfp.Fp.value d x = ok a ∧
           gfp.Fp.value d y = ok b ∧
           c.val = (a.val * b.val) % P.val := by
  obtain ⟨z, hz_eq, _, c, a, b, hc_eq, ha_eq, hb_eq, hc_val⟩ :=
    mul_value_spec d hP hP2 hx hy
  refine ⟨c, ?_, a, b, ha_eq, hb_eq, hc_val⟩
  rw [hz_eq, bind_ok]; exact hc_eq

/-! ## max_unreduced_additions overflow safety -/

/-- The `max_unreduced_additions` function returns `ok k` with
    `k * (P-1)² ≤ u128::MAX`, proving that `k` unreduced additions
    of products bounded by `(P-1)²` cannot overflow a `u128` accumulator.

    The function computes `k = u128::MAX / (P-1)²` (integer division),
    clamped to `usize::MAX`. The overflow safety follows from
    `Nat.div_mul_le_self`: `(a / b) * b ≤ a`. -/
theorem max_unreduced_additions_spec {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) (hP : ValidPrime P) :
    ∃ k, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions P d = ok k
    ∧ k.val * (P.val - 1) * (P.val - 1) ≤ core.num.U128.MAX.val := by
  have hspec :
      gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions P d
      ⦃ k => k.val * (P.val - 1) * (P.val - 1) ≤ core.num.U128.MAX.val ⦄ := by
    unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions
    step as ⟨i, hi⟩          -- cast U128 P
    have hi_val : i.val = P.val := by rw [hi]; exact U64.cast_U128_val_eq P
    step as ⟨i1, hi1, _⟩     -- i - 1#u128
    step as ⟨i2, hi2⟩        -- cast U128 P
    have hi2_val : i2.val = P.val := by rw [hi2]; exact U64.cast_U128_val_eq P
    step as ⟨i3, hi3, _⟩     -- i2 - 1#u128; auto-closed
    step as ⟨max_product, hmp⟩  -- i1 * i3
    · -- (P-1) * (P-1) ≤ U128.max
      have hi1_val : i1.val = P.val - 1 := by
        have := hi1; have := hi_val; scalar_tac
      have hi3_val : i3.val = P.val - 1 := by
        have := hi3; have := hi2_val; scalar_tac
      rw [hi1_val, hi3_val]
      exact MontArith.p_minus_one_sq_le_u128_max hP
    -- Establish value equalities
    have hi1_val : i1.val = P.val - 1 := by
      have := hi1; have := hi_val; scalar_tac
    have hi3_val : i3.val = P.val - 1 := by
      have := hi3; have := hi2_val; scalar_tac
    have hmp_val : max_product.val = (P.val - 1) * (P.val - 1) := by
      rw [hmp, hi1_val, hi3_val]
    by_cases hmp0 : max_product = 0#u128
    · -- max_product = 0, impossible for ValidPrime (P ≥ 2 ⟹ (P-1)² ≥ 1)
      exfalso
      have hmv : max_product.val = 0 := by
        have := congrArg UScalar.val hmp0; simpa using this
      rw [hmp_val] at hmv
      have : 0 < P.val - 1 := by have := hP.2.1; omega
      have := Nat.mul_pos this this
      omega
    · simp only [show ¬(max_product = 0#u128) from hmp0, ite_false]
      step as ⟨k, hk⟩       -- U128.MAX / max_product
      step as ⟨i4, hi4⟩     -- cast U128 Usize.MAX
      -- Key bound: k * (P-1)² ≤ U128.MAX (from integer division property)
      have hk_mp_bound : k.val * max_product.val ≤ core.num.U128.MAX.val := by
        rw [hk]; exact Nat.div_mul_le_self _ _
      by_cases hgt : k > i4
      · -- k > i4: return Usize.MAX
        simp only [hgt, ite_true, spec_ok]
        have hi4_val : i4.val = core.num.Usize.MAX.val := by
          rw [hi4]; exact UScalar.cast_val_mod_pow_greater_numBits_eq .U128
            core.num.Usize.MAX (by cases System.Platform.numBits_eq <;> simp [*])
        have husize_le_k : core.num.Usize.MAX.val ≤ k.val := by
          have : i4.val < k.val := hgt; omega
        calc core.num.Usize.MAX.val * (P.val - 1) * (P.val - 1)
            = core.num.Usize.MAX.val * ((P.val - 1) * (P.val - 1)) := by ring
          _ ≤ k.val * ((P.val - 1) * (P.val - 1)) :=
              Nat.mul_le_mul_right _ husize_le_k
          _ = k.val * max_product.val := by rw [← hmp_val]
          _ ≤ core.num.U128.MAX.val := hk_mp_bound
      · -- ¬(k > i4): return cast .Usize k
        simp only [hgt, ite_false, spec_ok]
        have hi4_val : i4.val = core.num.Usize.MAX.val := by
          rw [hi4]; exact UScalar.cast_val_mod_pow_greater_numBits_eq .U128
            core.num.Usize.MAX (by cases System.Platform.numBits_eq <;> simp [*])
        have hk_le : k.val ≤ core.num.Usize.MAX.val := by
          have : ¬(i4.val < k.val) := hgt; omega
        have hcast_val : (UScalar.cast .Usize k).val = k.val :=
          UScalar.cast_val_mod_pow_of_inBounds_eq .Usize k (by
            have hmax : core.num.Usize.MAX.val < 2 ^ UScalarTy.Usize.numBits := by
              simpa only [UScalar.size] using core.num.Usize.MAX.hSize
            omega)
        rw [hcast_val]
        calc k.val * (P.val - 1) * (P.val - 1)
            = k.val * ((P.val - 1) * (P.val - 1)) := by ring
          _ = k.val * max_product.val := by rw [← hmp_val]
          _ ≤ core.num.U128.MAX.val := hk_mp_bound
  exact result_spec_exists hspec

/-- The `max_unreduced_additions` function computes exactly
    `min(u128::MAX / (P-1)², usize::MAX)`, which is the largest value
    representable as `usize` such that accumulating that many `(P-1)²`
    products stays within `u128`.

    Together with `max_unreduced_additions_spec`, this gives the full
    correctness specification: the returned value equals the mathematical
    formula AND satisfies the overflow safety bound. -/
theorem max_unreduced_additions_value {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) (hP : ValidPrime P) :
    ∃ k, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions P d = ok k
    ∧ k.val = min (core.num.U128.MAX.val / ((P.val - 1) * (P.val - 1)))
                  core.num.Usize.MAX.val := by
  have hspec :
      gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions P d
      ⦃ k => k.val = min (core.num.U128.MAX.val / ((P.val - 1) * (P.val - 1)))
                         core.num.Usize.MAX.val ⦄ := by
    unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.max_unreduced_additions
    step as ⟨i, hi⟩
    have hi_val : i.val = P.val := by rw [hi]; exact U64.cast_U128_val_eq P
    step as ⟨i1, hi1, _⟩
    step as ⟨i2, hi2⟩
    have hi2_val : i2.val = P.val := by rw [hi2]; exact U64.cast_U128_val_eq P
    step as ⟨i3, hi3, _⟩     -- auto-closed
    step as ⟨max_product, hmp⟩
    · have hi1_val : i1.val = P.val - 1 := by
        have := hi1; have := hi_val; scalar_tac
      have hi3_val : i3.val = P.val - 1 := by
        have := hi3; have := hi2_val; scalar_tac
      rw [hi1_val, hi3_val]
      exact MontArith.p_minus_one_sq_le_u128_max hP
    have hi1_val : i1.val = P.val - 1 := by
      have := hi1; have := hi_val; scalar_tac
    have hi3_val : i3.val = P.val - 1 := by
      have := hi3; have := hi2_val; scalar_tac
    have hmp_val : max_product.val = (P.val - 1) * (P.val - 1) := by
      rw [hmp, hi1_val, hi3_val]
    by_cases hmp0 : max_product = 0#u128
    · exfalso
      have hmv : max_product.val = 0 := by
        have := congrArg UScalar.val hmp0; simpa using this
      rw [hmp_val] at hmv
      have : 0 < P.val - 1 := by have := hP.2.1; omega
      have := Nat.mul_pos this this; omega
    · simp only [show ¬(max_product = 0#u128) from hmp0, ite_false]
      step as ⟨k, hk⟩
      step as ⟨i4, hi4⟩
      have hi4_val : i4.val = core.num.Usize.MAX.val := by
        rw [hi4]; exact UScalar.cast_val_mod_pow_greater_numBits_eq .U128
          core.num.Usize.MAX (by cases System.Platform.numBits_eq <;> simp [*])
      have hk_val : k.val = core.num.U128.MAX.val / max_product.val := hk
      -- Connect k.val to the mathematical formula
      have hk_eq : k.val = core.num.U128.MAX.val / ((P.val - 1) * (P.val - 1)) := by
        rw [hk_val, hmp_val]
      by_cases hgt : k > i4
      · -- k > usize_max: return usize_max = min(k, usize_max)
        simp only [hgt, ite_true, spec_ok]
        have husize_le : core.num.Usize.MAX.val ≤
            core.num.U128.MAX.val / ((P.val - 1) * (P.val - 1)) := by
          rw [← hk_eq]; have : i4.val < k.val := hgt; omega
        symm; exact Nat.min_eq_right husize_le
      · -- k ≤ usize_max: return k = min(k, usize_max)
        simp only [hgt, ite_false, spec_ok]
        have hk_le : k.val ≤ core.num.Usize.MAX.val := by
          have : ¬(i4.val < k.val) := hgt; omega
        have hcast_val : (UScalar.cast .Usize k).val = k.val :=
          UScalar.cast_val_mod_pow_of_inBounds_eq .Usize k (by
            have hmax : core.num.Usize.MAX.val < 2 ^ UScalarTy.Usize.numBits := by
              simpa only [UScalar.size] using core.num.Usize.MAX.hSize
            omega)
        rw [hcast_val, hk_eq]
        symm; exact Nat.min_eq_left (by rw [← hk_eq]; exact hk_le)
  exact result_spec_exists hspec

/-- The unclamped division `u128::MAX / (P-1)²` is well-defined (positive divisor)
    and its product with `(P-1)²` does not exceed `u128::MAX`.
    Complements `max_unreduced_additions_value` (clamped value equality) and
    `max_unreduced_additions_spec` (overflow bound on the returned value). -/
theorem max_unreduced_additions_div_bound {P : Std.U64} (hP : ValidPrime P) :
    let mp := (P.val - 1) * (P.val - 1)
    0 < mp
    ∧ core.num.U128.MAX.val / mp * mp ≤ core.num.U128.MAX.val := by
  constructor
  · have := hP.2.1; exact Nat.mul_pos (by omega) (by omega)
  · exact Nat.div_mul_le_self _ _

/-! ## mod_pow_mont correctness -/

/-- Montgomery multiplication at the ℕ level: a * b * Rinv mod P.
    This is what redc(a * b as u128) computes for a, b < P. -/
private noncomputable def mont_mul_nat (Rinv P a b : ℕ) : ℕ := a * b * Rinv % P

/-- Specification of the mod_pow_mont loop. Mirrors the code structure exactly,
    with mont_mul_nat as the multiplication primitive. -/
private noncomputable def mont_pow_loop_spec (Rinv P base exp result : ℕ) : ℕ :=
  if exp = 0 then result
  else
    let result' := if exp % 2 = 1 then mont_mul_nat Rinv P result base else result
    let exp' := exp / 2
    let base' := if exp' > 0 then mont_mul_nat Rinv P base base else base
    mont_pow_loop_spec Rinv P base' exp' result'
termination_by exp
decreasing_by omega

private lemma mont_pow_loop_spec_step (Rinv P base exp result : ℕ) (hexp : 0 < exp) :
    mont_pow_loop_spec Rinv P base exp result =
      let result' := if exp % 2 = 1 then mont_mul_nat Rinv P result base else result
      let exp' := exp / 2
      let base' := if exp' > 0 then mont_mul_nat Rinv P base base else base
      mont_pow_loop_spec Rinv P base' exp' result' := by
  rw [mont_pow_loop_spec]; simp [show ¬(exp = 0) from by omega]

private lemma mont_pow_loop_spec_zero (Rinv P base result : ℕ) :
    mont_pow_loop_spec Rinv P base 0 result = result := by
  rw [mont_pow_loop_spec]; simp

/-- The pow loop invariant: values match the spec at every iteration. -/
private def MontPowLoopInv (Rinv P_val init_base init_exp init_result : ℕ)
    (state : Std.U64 × Std.U64 × Std.U64) : Prop :=
  let (base, exp, result) := state
  result.val < P_val ∧
  base.val < P_val ∧
  mont_pow_loop_spec Rinv P_val base.val exp.val result.val =
    mont_pow_loop_spec Rinv P_val init_base init_exp init_result

/-- Connecting redc to mont_mul_nat: redc(a*b) produces a*b*Rinv % P.
    Follows from redc_value_spec (r * R ≡ a*b mod P) and uniqueness of
    the modular inverse solution in [0, P). -/
private lemma redc_eq_mont_mul (P_val : ℕ) (hP_gt1 : 1 < P_val)
    (a_val b_val : ℕ)
    (Rinv : ℕ) (hRinv : MontArith.R * Rinv % P_val = 1 % P_val)
    (r_val : ℕ) (hr_lt : r_val < P_val)
    (hr_eq : r_val * 2 ^ 64 % P_val = (a_val * b_val) % P_val) :
    r_val = mont_mul_nat Rinv P_val a_val b_val := by
  unfold mont_mul_nat
  have hP_pos : 0 < P_val := by omega
  have hRinv1 : MontArith.R * Rinv % P_val = 1 := by
    rw [hRinv, Nat.mod_eq_of_lt hP_gt1]
  -- r * R * Rinv ≡ r (since R * Rinv ≡ 1 mod P)
  have hlhs : r_val * MontArith.R * Rinv % P_val = r_val % P_val := by
    have : r_val * MontArith.R * Rinv = r_val * (MontArith.R * Rinv) := by ring
    rw [this, Nat.mul_mod, hRinv1, mul_one, Nat.mod_mod_of_dvd _ (dvd_refl _)]
  -- r * R * Rinv ≡ a*b * Rinv (since r*R ≡ a*b mod P)
  have hrhs : r_val * MontArith.R * Rinv % P_val = a_val * b_val * Rinv % P_val := by
    conv_lhs => rw [Nat.mul_mod (r_val * MontArith.R) Rinv P_val,
                     show MontArith.R = 2 ^ 64 from rfl, hr_eq, ← Nat.mul_mod]
  -- Combine: r % P = a*b*Rinv % P, and r < P, so r = a*b*Rinv % P
  rw [Nat.mod_eq_of_lt hr_lt] at hlhs
  linarith [hlhs, hrhs]

/-- Helper: obtain redc result with value equation from the mul chain.
    Proves the monadic chain (lift cast, lift cast, mul, redc) returns
    ok r with r < P and r = mont_mul_nat Rinv P a b. -/
private lemma mont_mul_chain_value {P : Std.U64} (a b : Std.U64)
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (ha : a.val < P.val) (hb : b.val < P.val)
    (Rinv : ℕ) (hRinv : MontArith.R * Rinv % P.val = 1 % P.val) :
    ∃ r, (do let i1 ← lift (UScalar.cast .U128 a)
             let i2 ← lift (UScalar.cast .U128 b)
             let i3 ← i1 * i2
             gfp.montgomery.redc P i3) = ok r ∧
    r.val < P.val ∧ r.val = mont_mul_nat Rinv P.val a.val b.val := by
  have hspec : (do let i1 ← lift (UScalar.cast .U128 a)
                   let i2 ← lift (UScalar.cast .U128 b)
                   let i3 ← i1 * i2
                   gfp.montgomery.redc P i3)
      ⦃ r => r.val < P.val ∧ r.val = mont_mul_nat Rinv P.val a.val b.val ⦄ := by
    step as ⟨i1, hi1⟩
    step as ⟨i2, hi2⟩
    step as ⟨i3, hi3⟩
    have hi1_val : i1.val = a.val := by rw [hi1]; exact U64.cast_U128_val_eq a
    have hi2_val : i2.val = b.val := by rw [hi2]; exact U64.cast_U128_val_eq b
    have hi3_val : i3.val = a.val * b.val := by rw [hi3, hi1_val, hi2_val]
    have hbound : i3.val < P.val * 2 ^ 64 :=
      FpProgress.redc_precond hP ha hb hi3_val
    obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := redc_value_spec hP hP2 hbound
    rw [hr_eq]
    simp only [bind_ok, spec_ok]
    exact ⟨hr_lt, redc_eq_mont_mul P.val (by have := hP.2.1; omega)
      a.val b.val Rinv hRinv r.val hr_lt (by rw [hr_val, hi3_val])⟩
  exact result_spec_exists hspec

/-- The mod_pow_mont loop computes mont_pow_loop_spec. -/
private theorem mont_pow_loop_correct {P : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (Rinv : ℕ) (hRinv : MontArith.R * Rinv % P.val = 1 % P.val)
    (base exp result : Std.U64)
    (hinv : MontPowLoopInv Rinv P.val base.val exp.val result.val (base, exp, result)) :
    gfp.montgomery.mod_pow_mont_loop P base exp result
    ⦃ r => r.val = mont_pow_loop_spec Rinv P.val base.val exp.val result.val ∧
            r.val < P.val ⦄ := by
  obtain ⟨hr_bound, hb_bound, hstate⟩ := hinv
  unfold gfp.montgomery.mod_pow_mont_loop
  apply loop.spec (γ := ℕ)
    (measure := fun ((_, exp1, _) : Std.U64 × Std.U64 × Std.U64) => exp1.val)
    (inv := MontPowLoopInv Rinv P.val base.val exp.val result.val)
  · intro ⟨base1, exp1, result1⟩ ⟨hr1, hb1, hst1⟩
    dsimp only
    simp only [gfp.montgomery.mod_pow_mont_loop.body]
    by_cases hgt : exp1 > 0#u64
    · simp only [hgt, ite_true, Std.lift, bind_ok]
      have hexp1_pos : 0 < exp1.val := by scalar_tac
      -- Split on if (exp1 &&& 1) = 1
      split
      · -- Odd: multiply result by base
        rename_i h_bit
        have h_bit_mod : exp1.val % 2 = 1 := by
          have h1 : (exp1 &&& 1#u64).val = exp1.val % 2 := by
            rw [UScalar.val_and]; simp [Nat.and_one_is_mod]
          have h2 : (exp1 &&& 1#u64) = 1#u64 := h_bit
          have h3 : (1#u64 : Std.U64).val = 1 := by native_decide
          have h4 : (exp1 &&& 1#u64).val = 1 := by rw [h2, h3]
          linarith [h1, h4]
        -- Progress through the U128 multiply
        step as ⟨prod, hprod⟩  -- U128 mul
        -- Use redc_value_spec directly (to get both bound and value equation)
        have hprod_val : prod.val = result1.val * base1.val := by
          rw [hprod, U64.cast_U128_val_eq result1, U64.cast_U128_val_eq base1]
        have hbound : prod.val < P.val * 2 ^ 64 :=
          FpProgress.redc_precond hP hr1 hb1 hprod_val
        obtain ⟨result2, hresult2_eq, hresult2, hresult2_rval⟩ :=
          redc_value_spec hP hP2 hbound
        simp only [hresult2_eq, bind_ok]
        -- Value equation for result2
        have hresult2_val : result2.val =
            mont_mul_nat Rinv P.val result1.val base1.val :=
          redc_eq_mont_mul P.val hP.2.1 result1.val base1.val Rinv hRinv
            result2.val hresult2 (by rw [hresult2_rval, hprod_val])
        -- Continue: exp shift
        step as ⟨exp2, hexp2_val, _⟩
        have hexp2_eq : exp2.val = exp1.val / 2 := by
          simp [hexp2_val, Nat.shiftRight_eq_div_pow]
        have hexp2_lt : exp2.val < exp1.val := by
          rw [hexp2_eq]; exact Nat.div_lt_self hexp1_pos (by norm_num)
        split
        · -- exp2 > 0: square base
          step as ⟨sq, hsq⟩
          -- Use redc_value_spec directly for squaring
          have hsq_val : sq.val = base1.val * base1.val := by
            rw [hsq, U64.cast_U128_val_eq base1]
          have hbound_sq : sq.val < P.val * 2 ^ 64 :=
            FpProgress.redc_precond hP hb1 hb1 hsq_val
          obtain ⟨base2, hbase2_eq, hbase2, hbase2_rval⟩ :=
            redc_value_spec hP hP2 hbound_sq
          simp only [hbase2_eq, bind_ok]
          have hbase2_val : base2.val =
              mont_mul_nat Rinv P.val base1.val base1.val :=
            redc_eq_mont_mul P.val hP.2.1 base1.val base1.val Rinv hRinv
              base2.val hbase2 (by rw [hbase2_rval, hsq_val])
          simp only [spec_ok]
          refine And.intro ⟨hresult2, hbase2, ?_⟩ hexp2_lt
          rw [← hst1, mont_pow_loop_spec_step _ _ _ _ _ hexp1_pos]
          simp only [h_bit_mod, ite_true, hexp2_eq,
            show exp1.val / 2 > 0 from by scalar_tac, ite_true]
          congr 1 <;> assumption
        · -- exp2 = 0: don't square
          simp only [spec_ok]
          refine And.intro ⟨hresult2, hb1, ?_⟩ hexp2_lt
          rw [← hst1, mont_pow_loop_spec_step _ _ _ _ _ hexp1_pos]
          simp only [h_bit_mod, ite_true, hexp2_eq,
            show ¬(exp1.val / 2 > 0) from by scalar_tac, ite_false, hresult2_val]
      · -- Even: result unchanged
        rename_i h_bit
        have h_bit_mod : ¬(exp1.val % 2 = 1) := by
          have h1 : (exp1 &&& 1#u64).val = exp1.val % 2 := by
            rw [UScalar.val_and]; simp [Nat.and_one_is_mod]
          have h2 : ¬((exp1 &&& 1#u64) = 1#u64) := h_bit
          intro h3
          apply h2
          apply UScalar.val_eq_imp
          have h4 : (1#u64 : Std.U64).val = 1 := by native_decide
          rw [h1, h4, h3]
        step as ⟨exp2, hexp2_val, _⟩
        have hexp2_eq : exp2.val = exp1.val / 2 := by
          simp [hexp2_val, Nat.shiftRight_eq_div_pow]
        have hexp2_lt : exp2.val < exp1.val := by
          rw [hexp2_eq]; exact Nat.div_lt_self hexp1_pos (by norm_num)
        split
        · -- exp2 > 0: square base
          step as ⟨sq, hsq⟩
          -- Use redc_value_spec directly for squaring
          have hsq_val : sq.val = base1.val * base1.val := by
            rw [hsq, U64.cast_U128_val_eq base1]
          have hbound_sq : sq.val < P.val * 2 ^ 64 :=
            FpProgress.redc_precond hP hb1 hb1 hsq_val
          obtain ⟨base2, hbase2_eq, hbase2, hbase2_rval⟩ :=
            redc_value_spec hP hP2 hbound_sq
          simp only [hbase2_eq, bind_ok]
          have hbase2_val : base2.val =
              mont_mul_nat Rinv P.val base1.val base1.val :=
            redc_eq_mont_mul P.val hP.2.1 base1.val base1.val Rinv hRinv
              base2.val hbase2 (by rw [hbase2_rval, hsq_val])
          simp only [spec_ok]
          refine And.intro ⟨hr1, hbase2, ?_⟩ hexp2_lt
          rw [← hst1, mont_pow_loop_spec_step _ _ _ _ _ hexp1_pos]
          simp only [h_bit_mod, ite_false, hexp2_eq,
            show exp1.val / 2 > 0 from by scalar_tac, ite_true, hbase2_val]
        · -- exp2 = 0: don't square
          simp only [spec_ok]
          refine And.intro ⟨hr1, hb1, ?_⟩ hexp2_lt
          rw [← hst1, mont_pow_loop_spec_step _ _ _ _ _ hexp1_pos]
          simp only [h_bit_mod, ite_false, hexp2_eq,
            show ¬(exp1.val / 2 > 0) from by scalar_tac, ite_false]
    · -- exp = 0: done
      simp only [hgt, ite_false, spec_ok]
      have hexp0 : exp1.val = 0 := by scalar_tac
      constructor
      · rw [← hst1, hexp0, mont_pow_loop_spec_zero]
      · exact hr1
  · exact ⟨hr_bound, hb_bound, hstate⟩

/-- mont_mul_nat produces values less than P. -/
private lemma mont_mul_nat_lt (Rinv P a b : ℕ) (hP : 0 < P) :
    mont_mul_nat Rinv P a b < P := by
  exact Nat.mod_lt _ hP

/-- mod_pow_mont correctly computes mont_pow_loop_spec and produces a valid field element. -/
theorem mod_pow_mont_correct {P : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (base exp : Std.U64) (hb : base.val < P.val) :
    ∃ r Rinv, MontArith.R * Rinv % P.val = 1 % P.val ∧
    gfp.montgomery.mod_pow_mont P base exp = ok r ∧
    r.val = mont_pow_loop_spec Rinv P.val base.val exp.val (2 ^ 64 % P.val) ∧
    r.val < P.val := by
  obtain ⟨Rinv, hRinv⟩ := MontArith.R_inv_exists hP hP2
  unfold gfp.montgomery.mod_pow_mont
  simp only [gfp.montgomery.MontConsts.R_MOD_P]
  obtain ⟨rmod, hrmod_eq, hrmod_val⟩ := compute_r_mod_p_value hP
  simp only [hrmod_eq, bind_ok]
  have hrmod_lt : rmod.val < P.val := by
    rw [hrmod_val]; exact Nat.mod_lt _ (by have := hP.2.1; omega)
  have hinv : MontPowLoopInv Rinv P.val base.val exp.val rmod.val (base, exp, rmod) :=
    ⟨hrmod_lt, hb, rfl⟩
  have h := mont_pow_loop_correct hP hP2 Rinv hRinv base exp rmod hinv
  obtain ⟨r, hr_eq, hr_val, hr_lt⟩ := result_spec_exists h
  exact ⟨r, Rinv, hRinv, hr_eq, by rw [hr_val, hrmod_val], hr_lt⟩

/-! ## fp_pow_correct — connecting mod_pow_mont to mathematical exponentiation -/

/-- Pure ℕ from_mont: multiply by R⁻¹ and reduce mod P. -/
private noncomputable def from_mont_nat (Rinv P x : ℕ) : ℕ := x * Rinv % P

/-- Base case: from_mont_nat of R_MOD_P = 1, when R * Rinv ≡ 1 (mod P). -/
private lemma from_mont_r_mod_p {P : ℕ} (Rinv : ℕ) (hP : 0 < P)
    (hRinv : MontArith.R * Rinv % P = 1 % P) :
    from_mont_nat Rinv P (2 ^ 64 % P) = 1 % P := by
  unfold from_mont_nat
  rw [Nat.mod_mul_mod]
  show 2 ^ 64 * Rinv % P = 1 % P
  exact hRinv

/-- Inductive step: from_mont_nat distributes over mont_mul_nat.
    from_mont(a * b * Rinv % P) = from_mont(a) * from_mont(b) % P -/
private lemma from_mont_mont_mul {P : ℕ} (Rinv a b : ℕ) (hP : 0 < P)
    (hRinv : MontArith.R * Rinv % P = 1 % P) :
    from_mont_nat Rinv P (mont_mul_nat Rinv P a b) =
      from_mont_nat Rinv P a * from_mont_nat Rinv P b % P := by
  unfold from_mont_nat mont_mul_nat
  -- LHS = (a * b * Rinv % P) * Rinv % P
  -- RHS = (a * Rinv % P) * (b * Rinv % P) % P
  -- Both equal a * b * Rinv * Rinv % P
  conv_lhs => rw [Nat.mod_mul_mod]
  -- LHS = a * b * Rinv * Rinv % P
  conv_rhs =>
    rw [Nat.mul_mod (a * Rinv % P) (b * Rinv % P) P,
        Nat.mod_mod, Nat.mod_mod, ← Nat.mul_mod (a * Rinv) (b * Rinv) P]
  -- RHS = (a * Rinv) * (b * Rinv) % P = a * b * Rinv * Rinv % P
  congr 1; ring

/-- Generalized loop invariant: from_mont of the loop result equals
    from_mont(result) * from_mont(base)^exp % P. -/
private lemma mont_pow_loop_from_mont_gen {P : ℕ} (Rinv base exp result : ℕ)
    (hP : 0 < P) (hRinv : MontArith.R * Rinv % P = 1 % P) :
    from_mont_nat Rinv P (mont_pow_loop_spec Rinv P base exp result) =
      from_mont_nat Rinv P result * (from_mont_nat Rinv P base) ^ exp % P := by
  induction exp using Nat.strongRecOn generalizing base result with
  | _ exp ih =>
  by_cases hexp : exp = 0
  · -- Base case: exp = 0
    rw [hexp, mont_pow_loop_spec_zero, pow_zero, Nat.mul_one]
    exact (Nat.mod_eq_of_lt (Nat.mod_lt _ hP)).symm
  · -- Inductive case: exp > 0
    rw [mont_pow_loop_spec_step _ _ _ _ _ (by omega)]
    -- Inline the let bindings manually
    show from_mont_nat Rinv P (mont_pow_loop_spec Rinv P
      (if exp / 2 > 0 then mont_mul_nat Rinv P base base else base)
      (exp / 2)
      (if exp % 2 = 1 then mont_mul_nat Rinv P result base else result)) =
      from_mont_nat Rinv P result * from_mont_nat Rinv P base ^ exp % P
    -- Apply IH
    have hexp'_lt : exp / 2 < exp := Nat.div_lt_self (by omega) (by norm_num)
    rw [ih (exp / 2) hexp'_lt]
    -- Goal: from_mont(result') * from_mont(base')^(exp/2) % P
    --     = from_mont(result) * from_mont(base)^exp % P
    set fb := from_mont_nat Rinv P base
    set fr := from_mont_nat Rinv P result
    -- Key identity: from_mont(result')
    have hresult' : from_mont_nat Rinv P
        (if exp % 2 = 1 then mont_mul_nat Rinv P result base else result) % P =
        fr * fb ^ (exp % 2) % P := by
      split
      · rename_i h_odd
        rw [h_odd, pow_one, from_mont_mont_mul _ _ _ hP hRinv, Nat.mod_mod_of_dvd _ (dvd_refl P)]
      · rename_i h_even
        have : exp % 2 = 0 := by omega
        rw [this, pow_zero, Nat.mul_one]
    -- Key identity: from_mont(base')^(exp/2)
    have hbase' : (from_mont_nat Rinv P
        (if exp / 2 > 0 then mont_mul_nat Rinv P base base else base)) ^ (exp / 2) % P =
        fb ^ (2 * (exp / 2)) % P := by
      split
      · rw [from_mont_mont_mul _ _ _ hP hRinv]
        rw [Nat.pow_mod (fb * fb % P) (exp / 2) P,
            Nat.mod_mod_of_dvd _ (dvd_refl P),
            ← Nat.pow_mod (fb * fb) (exp / 2) P,
            ← sq, ← pow_mul]
      · rename_i h
        push_neg at h
        have hez : exp / 2 = 0 := by omega
        simp only [hez, Nat.mul_zero, pow_zero]
    -- Combine
    have hexp_eq : exp = 2 * (exp / 2) + exp % 2 := by omega
    -- LHS = from_mont(result') * from_mont(base')^(exp/2) % P
    -- = (from_mont(result') % P) * (from_mont(base')^(exp/2) % P) % P
    rw [Nat.mul_mod, hresult', hbase', ← Nat.mul_mod]
    -- Goal: fr * fb^(exp%2) * fb^(2*(exp/2)) % P = fr * fb^exp % P
    -- Rewrite only the RHS occurrence of exp in fb^exp
    conv_rhs => rw [show exp = exp % 2 + 2 * (exp / 2) from by omega, pow_add]
    ring_nf

/-- Instantiation: from_mont of the full power computation equals from_mont(base)^exp % P. -/
private lemma mont_pow_loop_from_mont {P : ℕ} (Rinv base exp : ℕ)
    (hP : 1 < P) (hRinv : MontArith.R * Rinv % P = 1 % P) :
    from_mont_nat Rinv P (mont_pow_loop_spec Rinv P base exp (2 ^ 64 % P)) =
      (from_mont_nat Rinv P base) ^ exp % P := by
  rw [mont_pow_loop_from_mont_gen _ _ _ _ (by omega) hRinv,
      from_mont_r_mod_p _ (by omega) hRinv, Nat.mod_eq_of_lt hP, one_mul]

/-- from_mont on actual Rust code matches from_mont_nat on the ℕ spec.
    If r.val < P.val and from_mont P r = ok v, then v.val = from_mont_nat Rinv P r.val. -/
private lemma from_mont_val_eq_nat {P : Std.U64} {r : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hr_lt : r.val < P.val)
    (Rinv : ℕ) (hRinv : MontArith.R * Rinv % P.val = 1 % P.val) :
    ∃ v, gfp.montgomery.from_mont P r = ok v ∧
      v.val = from_mont_nat Rinv P.val r.val := by
  obtain ⟨v, hv_eq, hv_lt, hv_val⟩ := from_mont_value hP hP2 hr_lt
  refine ⟨v, hv_eq, ?_⟩
  -- hv_val: v.val * 2^64 % P.val = r.val
  -- Need: v.val = r.val * Rinv % P.val
  -- From v.val * R ≡ r.val (mod P) and R * Rinv ≡ 1 (mod P):
  -- v.val * R * Rinv ≡ r.val * Rinv (mod P)
  -- v.val ≡ r.val * Rinv (mod P)
  -- Both sides < P, so equal.
  unfold from_mont_nat
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  have hRinv1 : MontArith.R * Rinv % P.val = 1 := by
    rw [hRinv, Nat.mod_eq_of_lt hP.2.1]
  -- v * R * Rinv % P = v % P = v (since v < P)
  have h1 : v.val * MontArith.R * Rinv % P.val = v.val := by
    have : v.val * MontArith.R * Rinv = v.val * (MontArith.R * Rinv) := by ring
    rw [this, Nat.mul_mod, hRinv1, mul_one, Nat.mod_mod_of_dvd _ (dvd_refl _),
        Nat.mod_eq_of_lt hv_lt]
  -- v * R * Rinv % P = r * Rinv % P (since v*R ≡ r mod P)
  have h2 : v.val * MontArith.R * Rinv % P.val = r.val * Rinv % P.val := by
    have : v.val * MontArith.R * Rinv % P.val =
        (v.val * 2 ^ 64 % P.val) * Rinv % P.val := by
      rw [show v.val * MontArith.R * Rinv = v.val * 2 ^ 64 * Rinv from rfl]
      exact (mod_mul_left (v.val * 2 ^ 64) Rinv P.val).symm
    rw [this, hv_val]
  linarith

/-- **fp_pow_correct**: Exponentiation in Montgomery form matches mathematical
    exponentiation of the canonical value.

    For any valid prime P > 2, base < P, and exponent exp:
    ```rust
    let pow_result = mod_pow_mont(P, base, exp);
    let r = from_mont(P, pow_result);
    // r = from_mont(base)^exp % P
    ```
-/
theorem fp_pow_correct {P : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (base exp : Std.U64) (hb : base.val < P.val) :
    ∃ r, (do
      let pow_result ← gfp.montgomery.mod_pow_mont P base exp
      gfp.montgomery.from_mont P pow_result) = ok r ∧
    ∃ vb, gfp.montgomery.from_mont P base = ok vb ∧
          r.val = vb.val ^ exp.val % P.val := by
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  -- Get mod_pow_mont result
  obtain ⟨pow_result, Rinv, hRinv, hpow_eq, hpow_val, hpow_lt⟩ :=
    mod_pow_mont_correct hP hP2 base exp hb
  -- Get from_mont of pow_result
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := from_mont_value hP hP2 hpow_lt
  -- Get from_mont of base
  obtain ⟨vb, hvb_eq, hvb_lt, hvb_val⟩ := from_mont_value hP hP2 hb
  refine ⟨r, ?_, vb, hvb_eq, ?_⟩
  · -- Computation succeeds
    simp only [hpow_eq, bind_ok]; exact hr_eq
  · -- Value equation: r.val = vb.val ^ exp.val % P.val
    -- r = from_mont_nat(pow_result) (on ℕ level)
    -- pow_result = mont_pow_loop_spec Rinv P base exp (R%P)
    -- from_mont_nat(mont_pow_loop_spec ...) = from_mont_nat(base)^exp % P
    -- from_mont_nat(base) = vb.val

    -- Step 1: r.val = from_mont_nat Rinv P pow_result.val
    obtain ⟨r', hr'_eq, hr'_val⟩ := from_mont_val_eq_nat hP hP2 hpow_lt Rinv hRinv
    have hr_uniq : r = r' := by
      have : gfp.montgomery.from_mont P pow_result = ok r := hr_eq
      rw [this] at hr'_eq; exact Result.ok_injective hr'_eq
    rw [hr_uniq] at *; clear hr_uniq

    -- Step 2: vb.val = from_mont_nat Rinv P base.val
    obtain ⟨vb', hvb'_eq, hvb'_val⟩ := from_mont_val_eq_nat hP hP2 hb Rinv hRinv
    have hvb_uniq : vb = vb' := by
      rw [hvb_eq] at hvb'_eq; exact Result.ok_injective hvb'_eq
    rw [hvb_uniq] at *; clear hvb_uniq

    -- Step 3: from_mont_nat(mont_pow_loop_spec ...) = from_mont_nat(base)^exp % P
    have hkey := mont_pow_loop_from_mont Rinv base.val exp.val hP.2.1 hRinv

    -- Step 4: chain
    rw [hr'_val, hpow_val, hkey, hvb'_val]

/-! ## Fermat's little theorem at ℕ level -/

/-- Fermat's little theorem at the ℕ level: a^(P-2) * a ≡ 1 (mod P) for 0 < a < P, P prime.
    Follows from a^(P-1) ≡ 1 (mod P) and a^(P-1) = a^(P-2) * a. -/
private lemma fermat_inv_nat {P : ℕ} (hP : Nat.Prime P) (a : ℕ)
    (ha_pos : 0 < a) (ha_lt : a < P) :
    a ^ (P - 2) * a % P = 1 := by
  have hP2 : 2 ≤ P := hP.two_le
  -- a^(P-1) = a^(P-2) * a
  have hpow : a ^ (P - 1) = a ^ (P - 2) * a := by
    rw [show P - 1 = (P - 2) + 1 from by omega, pow_succ]
  -- Fermat in ZMod: (a : ZMod P)^(P-1) = 1
  haveI : Fact (Nat.Prime P) := ⟨hP⟩
  have ha_ne : (a : ZMod P) ≠ 0 := by
    rw [Ne, ZMod.natCast_eq_zero_iff]
    exact fun h => by have := Nat.le_of_dvd ha_pos h; omega
  have hfermat := ZMod.pow_card_sub_one_eq_one ha_ne
  -- Transfer to ℕ: a^(P-1) % P = 1
  have hfermat_nat : a ^ (P - 1) % P = 1 := by
    -- Transfer: (↑a : ZMod P)^(P-1) = 1 → a^(P-1) % P = 1
    have h1 : (↑(a ^ (P - 1)) : ZMod P) = ↑(1 : ℕ) := by
      push_cast; exact hfermat
    rw [ZMod.natCast_eq_natCast_iff] at h1
    -- h1 : a ^ (P - 1) ≡ 1 [MOD P], i.e., a^(P-1) % P = 1 % P
    rwa [Nat.ModEq, Nat.mod_eq_of_lt hP.one_lt] at h1
  rw [← hpow]; exact hfermat_nat

/-- from_mont of a nonzero Montgomery element is nonzero mod P. -/
private lemma from_mont_val_nonzero {P : Std.U64} {a : Std.U64}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (ha : a.val < P.val) (hne : a.val ≠ 0) :
    ∃ r, gfp.montgomery.from_mont P a = ok r ∧ r.val < P.val ∧ r.val ≠ 0 := by
  obtain ⟨r, hr_eq, hr_lt, hr_val⟩ := from_mont_value hP hP2 ha
  refine ⟨r, hr_eq, hr_lt, ?_⟩
  -- If r = 0 then r * R % P = 0, but hr_val says r * R % P = a, and a ≠ 0
  intro h0
  rw [h0, Nat.zero_mul, Nat.zero_mod] at hr_val
  exact hne hr_val.symm

/-! ## fp_inv_correct -/

/-- **fp_inv_correct**: `inv` computes the multiplicative inverse (Fermat's
    little theorem). For any valid prime P > 2 and bounded `x` with nonzero
    word: `inv(x)` returns `some z` where `value(z) · value(x) ≡ 1 (mod P)`.
    Holds for ALL valid primes (specialized OR Montgomery storage); no
    `use_specialized_storage` hypothesis. -/
theorem fp_inv_correct {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2) (hx : x.1.val < P.val) (hne : x.1.val ≠ 0) :
    ∃ z, gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.inv d x
      = ok (some z) ∧ z.1.val < P.val ∧
    ∃ c a, gfp.Fp.value d z = ok c ∧
           gfp.Fp.value d x = ok a ∧
           c.val * a.val % P.val = 1 := by
  have hP_pos : 0 < P.val := by have := hP.2.1; omega
  have hP_ge3 : P.val ≥ 3 := by have h1 := hP.2.1; omega
  have hself_ne0 : ¬(x.1 = 0#u64) := fun h => hne (congrArg UScalar.val h ▸ rfl)
  have hP_ne2 : ¬(P = 2#u64) := fun h => hP2 (congrArg UScalar.val h ▸ rfl)
  -- e = P - 2
  have he : ∃ e : Std.U64, P - 2#u64 = ok e ∧ e.val = P.val - 2 := by
    have hspec : P - 2#u64 ⦃ r => r.val = P.val - 2 ⦄ := by step; scalar_tac
    obtain ⟨e, he_eq, he_val⟩ := result_spec_exists hspec
    exact ⟨e, he_eq, he_val⟩
  obtain ⟨e, he_eq, he_val⟩ := he
  have hfermat : x.1.val ^ (P.val - 2) * x.1.val % P.val = 1 :=
    fermat_inv_nat hP.1 x.1.val (by omega) hx
  unfold gfp.Fp.Insts.Gf2_coreFieldTraitsFiniteFieldFieldVecFpU64U128.inv
  simp only [gfp.Fp.uncurry_fst, hself_ne0, ite_false, hP_ne2]
  obtain ⟨b_spec, hb_spec⟩ := Specialized.use_specialized_storage_total P hP.2.1
  simp only [hb_spec, bind_ok]
  by_cases hspec : b_spec = true
  · -- Specialized: inv = some (inv_loop P 1 x.1 (P-2)); value = stored word
    subst hspec
    simp only [if_true, he_eq, bind_ok]
    obtain ⟨inv_r, hil_eq, hil_lt, hil_val⟩ :=
      Specialized.inv_loop_value hP 1#u64 x.1 e (by
        have : (1#u64 : Std.U64).val = 1 := by native_decide
        omega) hx
    have h1v : (1#u64 : Std.U64).val = 1 := by native_decide
    have hil_val' : inv_r.val = x.1.val ^ (P.val - 2) % P.val := by
      rw [hil_val, h1v, Nat.one_mul, he_val]
    have hz : (gfp.Fp.ofWord (M := M) (P := P) inv_r).1.val < P.val := by
      rw [gfp.Fp.ofWord_fst]; exact hil_lt
    have hvz := fp_value_specialized d hP hP2 hz hb_spec
    rw [gfp.Fp.ofWord_fst] at hvz
    refine ⟨gfp.Fp.ofWord inv_r, ?_, hz, inv_r, x.1, hvz,
      fp_value_specialized d hP hP2 hx hb_spec, ?_⟩
    · rw [hil_eq, bind_ok]
      exact congrArg (fun w => ok (some w)) (gfp.Fp.ext (gfp.Fp.ofWord_fst inv_r).symm)
    · rw [hil_val']
      rw [Nat.mul_mod (x.1.val ^ (P.val - 2) % P.val) x.1.val P.val,
          Nat.mod_mod_of_dvd _ (dvd_refl P.val), ← Nat.mul_mod]
      exact hfermat
  · -- Montgomery: inv = some (mod_pow_mont P x.1 (P-2)); value = from_mont
    have hbf : b_spec = false := Bool.not_eq_true b_spec |>.mp hspec
    subst hbf
    rw [if_neg (by decide)]
    simp only [he_eq, bind_ok]
    obtain ⟨inv_r, hinv_eq, hinv_lt⟩ :=
      FpProgress.mod_pow_mont_progress hP x.1 e hx
    have hz : (gfp.Fp.ofWord (M := M) (P := P) inv_r).1.val < P.val := by
      rw [gfp.Fp.ofWord_fst]; exact hinv_lt
    refine ⟨gfp.Fp.ofWord inv_r, ?_, hz, ?_⟩
    · rw [hinv_eq, bind_ok]
      exact congrArg (fun w => ok (some w)) (gfp.Fp.ext (gfp.Fp.ofWord_fst inv_r).symm)
    obtain ⟨vs, hvs_eq, hvs_lt, hvs_val⟩ := from_mont_value hP hP2 hx
    obtain ⟨r_pow, hr_pow_eq, vs', hvs'_eq, hr_pow_val⟩ :=
      fp_pow_correct hP hP2 x.1 e hx
    have hvs'_eq2 : vs' = vs := by
      rw [hvs_eq] at hvs'_eq; exact (Result.ok_injective hvs'_eq).symm
    rw [hvs'_eq2] at hr_pow_val
    have hr_pow_is_vi : gfp.montgomery.from_mont P inv_r = ok r_pow := by
      simp only [hinv_eq, bind_ok] at hr_pow_eq; exact hr_pow_eq
    have hvz := fp_value_montgomery d hP hP2 hz hb_spec
    rw [gfp.Fp.ofWord_fst] at hvz
    refine ⟨r_pow, vs, ?_, ?_, ?_⟩
    · rw [hvz]; exact hr_pow_is_vi
    · rw [fp_value_montgomery d hP hP2 hx hb_spec]; exact hvs_eq
    · have hvs_ne : vs.val ≠ 0 := by
        intro h0; rw [h0, Nat.zero_mul, Nat.zero_mod] at hvs_val; exact hne hvs_val.symm
      have hfermat_vs : vs.val ^ (P.val - 2) * vs.val % P.val = 1 :=
        fermat_inv_nat hP.1 vs.val (by omega) hvs_lt
      rw [hr_pow_val, he_val,
          Nat.mul_mod (vs.val ^ (P.val - 2) % P.val) vs.val P.val,
          Nat.mod_mod_of_dvd _ (dvd_refl P.val), ← Nat.mul_mod]
      exact hfermat_vs

/-- **fp_div_correct**: `div(x, y)` computes `x · y⁻¹`. For any valid prime
    P > 2 and bounded `x, y` with nonzero word in `y`: reading the result
    back via `gfp.Fp.value` satisfies `c · value(y) ≡ value(x) (mod P)`.
    Holds for ALL valid primes (specialized or Montgomery); no
    `use_specialized_storage` hypothesis. -/
theorem fp_div_correct {M : Type _} {P : Std.U64}
    (d : field.resources.ResourceMarker M) {x y : gfp.Fp M P}
    (hP : ValidPrime P) (hP2 : P.val ≠ 2)
    (hx : x.1.val < P.val) (hy : y.1.val < P.val) (hne : y.1.val ≠ 0) :
    ∃ c, (do
      let z ← gfp.Fp.Insts.CoreOpsArithDivFpFp.div d x y
      gfp.Fp.value d z) = ok c ∧
    ∃ a b, gfp.Fp.value d x = ok a ∧
           gfp.Fp.value d y = ok b ∧
           b.val ≠ 0 ∧
           c.val * b.val % P.val = a.val % P.val := by
  -- inv(y): some w with value(w)·value(y) ≡ 1
  obtain ⟨w, hinv_eq, hw_lt, vi, vs, hvi_eq, hvs_eq, hvi_vs⟩ :=
    fp_inv_correct d hP hP2 hy hne
  -- mul(x, w) then value: c = value(x)·value(w) mod P
  obtain ⟨c, hc_eq, va, va_inv, hva_eq, hva_inv_eq, hc_val⟩ :=
    fp_mul_correct d hP hP2 hx hw_lt
  have hva_inv_vi : va_inv = vi := by
    rw [hva_inv_eq] at hvi_eq; exact Result.ok_injective hvi_eq
  rw [hva_inv_vi] at hc_val
  -- value(y) is nonzero: vi·vs ≡ 1
  have hvs_ne : vs.val ≠ 0 := by
    intro h0
    rw [h0, Nat.mul_zero, Nat.zero_mod] at hvi_vs
    exact absurd hvi_vs (by norm_num)
  -- Assemble div = inv, expect, then mul with the same dictionary
  have hdiv_eq : (do
      let z ← gfp.Fp.Insts.CoreOpsArithDivFpFp.div d x y
      gfp.Fp.value d z) = ok c := by
    unfold gfp.Fp.Insts.CoreOpsArithDivFpFp.div
    simp only [hinv_eq, bind_ok, core.option.Option.expect, Result.ofOption]
    exact hc_eq
  refine ⟨c, hdiv_eq, va, vs, hva_eq, hvs_eq, hvs_ne, ?_⟩
  rw [hc_val]
  rw [Nat.mul_mod ((va.val * vi.val) % P.val) vs.val P.val,
      Nat.mod_mod_of_dvd _ (dvd_refl _), ← Nat.mul_mod]
  have : va.val * vi.val * vs.val = va.val * (vi.val * vs.val) := by ring
  rw [this, Nat.mul_mod va.val (vi.val * vs.val) P.val, hvi_vs, mul_one,
      Nat.mod_mod_of_dvd _ (dvd_refl _)]

end MontRoundtrip

end
