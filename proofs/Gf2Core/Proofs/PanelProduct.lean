/-
  Gf2Core.Proofs.PanelProduct — the recombination-and-fold identities of the
  extension-field product routes (@/issue/b2bbf595), following the proof
  sketch `.jit/docs/47c1538f-gfpn-sota-gaps/proof-sketch.md` of @/issue/f64e7f9c:
  Karatsuba recombination (L-K1, L-K2, L-K3, `kara_coeff_mul`), evaluation and
  interpolation (L-E1, L-E2), the fold (L-F1, L-F2), delayed reduction (L-D1,
  L-D2, L-D3, L-D4) and the lift to matrices (L-M1, L-M2).

  Binding mode: abstract model plus refinement. `scripts/verify-lean.sh`
  compiles the panel route out under `cfg(verify_lean)` and marks
  `gf2_core::field` and `gf2_core::gfpn::quotient` opaque, so every statement
  is a theorem about the `QuotientReduction` model (`pad`, `red`, `vmul`,
  `foldDown`) over any field `B` and monic `f`, or about a bilinear map `μ`
  standing for the base product. Each lemma names its refinement anchor, a
  Rust test that decides the same statement on the production path in
  `crates/gf2-core/src/field/panel_gemm.rs`,
  `crates/gf2-core/src/gfpn/quotient.rs` or `crates/gf2-core/src/field/vec.rs`.

  Axiom footprint: this module declares no axiom and contains no `sorry`.
  Every theorem rests on `propext`, `Classical.choice` and `Quot.sound` alone,
  and `points_injective` on `propext` and `Quot.sound`.
-/
import Mathlib.LinearAlgebra.Lagrange
import Mathlib.LinearAlgebra.BilinearMap
import Mathlib.Data.Matrix.Mul
import Gf2Core.Proofs.QuotientReduction

set_option maxHeartbeats 1600000

noncomputable section

namespace PanelProduct

open Polynomial QuotientReduction Finset

variable {B : Type*} [Field B]

/-! ## L-K — Karatsuba recombination -/

section Karatsuba

variable {M N P : Type*} [AddCommGroup M] [Module B M] [AddCommGroup N] [Module B N]
  [AddCommGroup P] [Module B P] (μ : M →ₗ[B] N →ₗ[B] P)

/-- Mirrors `karatsuba`; reads only indices `< d`. -/
def kara : ℕ → (ℕ → M) → (ℕ → N) → ℕ → P
  | 0, _, _, _ => 0
  | 1, a, b, k => if k = 0 then μ (a 0) (b 0) else 0
  | 2, a, b, k =>
      let p0 := μ (a 0) (b 0)
      let p2 := μ (a 1) (b 1)
      let p1 := μ (a 0 + a 1) (b 0 + b 1) - p0 - p2
      if k = 0 then p0 else if k = 1 then p1 else if k = 2 then p2 else 0
  | 3, a, b, k =>
      let p0 := μ (a 0) (b 0)
      let p1 := μ (a 1) (b 1)
      let p2 := μ (a 2) (b 2)
      let p01 := μ (a 0 + a 1) (b 0 + b 1) - p0 - p1
      let p02 := μ (a 0 + a 2) (b 0 + b 2) - p0 - p2 + p1
      let p12 := μ (a 1 + a 2) (b 1 + b 2) - p1 - p2
      if k = 0 then p0 else if k = 1 then p01 else if k = 2 then p02
      else if k = 3 then p12 else if k = 4 then p2 else 0
  | (d + 4), a, b, k =>
      let h := (d + 5) / 2
      let low := kara h a b
      let high := kara (d + 4 - h) (fun i => a (h + i)) (fun i => b (h + i))
      let mid := kara h (fun i => a i + if i < d + 4 - h then a (h + i) else 0)
        (fun i => b i + if i < d + 4 - h then b (h + i) else 0)
      low k + (if 2 * h ≤ k then high (k - 2 * h) else 0)
        + (if h ≤ k then mid (k - h) - low (k - h) - high (k - h) else 0)
termination_by d => d
decreasing_by all_goals omega

/-- The schoolbook coefficient, restricted to indices below `d`. -/
def conv (d : ℕ) (a : ℕ → M) (b : ℕ → N) (h : ℕ) : P :=
  ∑ st ∈ Finset.antidiagonal h with st.1 < d ∧ st.2 < d, μ (a st.1) (b st.2)

/-- The rectangular double-sum form of a restricted convolution. -/
def cv (S T : ℕ) (a : ℕ → M) (b : ℕ → N) (k : ℕ) : P :=
  ∑ s ∈ range S, ∑ t ∈ range T, if s + t = k then μ (a s) (b t) else 0

theorem conv_eq_cv (d : ℕ) (a : ℕ → M) (b : ℕ → N) (k : ℕ) :
    conv μ d a b k = cv μ d d a b k := by
  classical
  unfold conv cv
  rw [← Finset.sum_product' (f := fun s t => if s + t = k then μ (a s) (b t) else 0),
    ← Finset.sum_filter]
  refine Finset.sum_bij' (fun st _ => st) (fun st _ => st) ?_ ?_ ?_ ?_ ?_
  · intro st hst
    simp only [mem_filter, mem_antidiagonal] at hst
    simp [hst.1, hst.2.1, hst.2.2]
  · intro st hst
    simp only [mem_filter, mem_product, mem_range] at hst
    simp [hst.1.1, hst.1.2, hst.2]
  · intros; rfl
  · intros; rfl
  · intros; rfl

theorem cv_add_left (S T : ℕ) (a a' : ℕ → M) (b : ℕ → N) (k : ℕ) :
    cv μ S T (fun i => a i + a' i) b k = cv μ S T a b k + cv μ S T a' b k := by
  unfold cv
  rw [← Finset.sum_add_distrib]
  refine Finset.sum_congr rfl fun s _ => ?_
  rw [← Finset.sum_add_distrib]
  refine Finset.sum_congr rfl fun t _ => ?_
  split_ifs <;> simp

theorem cv_add_right (S T : ℕ) (a : ℕ → M) (b b' : ℕ → N) (k : ℕ) :
    cv μ S T a (fun i => b i + b' i) k = cv μ S T a b k + cv μ S T a b' k := by
  unfold cv
  rw [← Finset.sum_add_distrib]
  refine Finset.sum_congr rfl fun s _ => ?_
  rw [← Finset.sum_add_distrib]
  refine Finset.sum_congr rfl fun t _ => ?_
  split_ifs <;> simp

/-- Shifting the left factor by `c` shifts the convolution by `c`. -/
theorem cv_split_left (S S' T : ℕ) (a : ℕ → M) (b : ℕ → N) (k : ℕ) :
    cv μ (S + S') T a b k = cv μ S T a b k
      + if S ≤ k then cv μ S' T (fun i => a (S + i)) b (k - S) else 0 := by
  unfold cv
  rw [Finset.sum_range_add]
  congr 1
  split_ifs with hk
  · refine Finset.sum_congr rfl fun s _ => Finset.sum_congr rfl fun t _ => ?_
    split_ifs <;> first | rfl | omega
  · refine (Finset.sum_eq_zero fun s _ => Finset.sum_eq_zero fun t _ => ?_)
    split_ifs <;> first | rfl | omega

theorem cv_split_right (S T T' : ℕ) (a : ℕ → M) (b : ℕ → N) (k : ℕ) :
    cv μ S (T + T') a b k = cv μ S T a b k
      + if T ≤ k then cv μ S T' a (fun i => b (T + i)) (k - T) else 0 := by
  unfold cv
  split_ifs with hk
  · rw [← Finset.sum_add_distrib]
    refine Finset.sum_congr rfl fun s _ => ?_
    rw [Finset.sum_range_add]
    congr 1
    refine Finset.sum_congr rfl fun t _ => ?_
    split_ifs <;> first | rfl | omega
  · rw [add_zero]
    refine Finset.sum_congr rfl fun s _ => ?_
    rw [Finset.sum_range_add, add_eq_left]
    refine Finset.sum_eq_zero fun t _ => ?_
    split_ifs <;> first | rfl | omega

/-- A left factor vanishing from index `m` on only sees its first `m` terms. -/
theorem cv_tail_left {S m : ℕ} (hm : m ≤ S) (T : ℕ) (a : ℕ → M) (b : ℕ → N)
    (ha : ∀ i, m ≤ i → a i = 0) (k : ℕ) :
    cv μ S T a b k = cv μ m T a b k := by
  unfold cv
  obtain ⟨e, rfl⟩ := Nat.exists_eq_add_of_le hm
  rw [Finset.sum_range_add, add_eq_left]
  refine Finset.sum_eq_zero fun s _ => Finset.sum_eq_zero fun t _ => ?_
  split_ifs <;> simp [ha (m + s) (by omega)]

theorem cv_tail_right (S : ℕ) {T m : ℕ} (hm : m ≤ T) (a : ℕ → M) (b : ℕ → N)
    (hb : ∀ i, m ≤ i → b i = 0) (k : ℕ) :
    cv μ S T a b k = cv μ S m a b k := by
  unfold cv
  obtain ⟨e, rfl⟩ := Nat.exists_eq_add_of_le hm
  refine Finset.sum_congr rfl fun s _ => ?_
  rw [Finset.sum_range_add, add_eq_left]
  refine Finset.sum_eq_zero fun t _ => ?_
  split_ifs <;> simp [hb (m + t) (by omega)]

theorem cv_congr {S T : ℕ} {a a' : ℕ → M} {b b' : ℕ → N}
    (ha : ∀ i < S, a i = a' i) (hb : ∀ i < T, b i = b' i) (k : ℕ) :
    cv μ S T a b k = cv μ S T a' b' k := by
  unfold cv
  refine Finset.sum_congr rfl fun s hs => Finset.sum_congr rfl fun t ht => ?_
  rw [ha s (mem_range.mp hs), hb t (mem_range.mp ht)]

/-- **L-K1.** The `d = 2` arm of `karatsuba` (three products) is the schoolbook
convolution. No commutativity is used, so the identity holds for matrix panels.

Production path: the arm `2` of `karatsuba` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`).

Refinement anchors: `karatsuba_matches_schoolbook_convolution` (`d = 2`) in the
test module of `crates/gf2-core/src/field/panel_gemm.rs`, and
`quadratic_tower_matches_generic`, `const_quotients_of_one_degree_match_generic`
and `montgomery_prime_base_matches_generic` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`. -/
theorem kara_two (a : ℕ → M) (b : ℕ → N) : ∀ h, kara μ 2 a b h = conv μ 2 a b h := by
  intro h
  rw [conv_eq_cv]
  simp only [kara, cv, Finset.sum_range_succ, Finset.sum_range_zero, zero_add]
  rcases h with _ | _ | _ | h
  · simp
  · simp only [map_add, LinearMap.add_apply]; simp; abel
  · simp
  · simp

/-- **L-K2.** The `d = 3` arm of `karatsuba` (six products) is the schoolbook
convolution; its coefficient of `t²` is `p₀₂ - p₀ - p₂ + p₁`.

Production path: the arm `3` of `karatsuba` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`).

Refinement anchors: `karatsuba_matches_schoolbook_convolution` (`d = 3`) in the
test module of `crates/gf2-core/src/field/panel_gemm.rs`, and
`cubic_tower_matches_generic` and `cubic_comparison_modulus_matches_generic` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`. -/
theorem kara_three (a : ℕ → M) (b : ℕ → N) : ∀ h, kara μ 3 a b h = conv μ 3 a b h := by
  intro h
  rw [conv_eq_cv]
  simp only [kara, cv, Finset.sum_range_succ, Finset.sum_range_zero, zero_add]
  rcases h with _ | _ | _ | _ | _ | h
  · simp
  · simp only [map_add, LinearMap.add_apply]; simp; abel
  · simp only [map_add, LinearMap.add_apply]; simp; abel
  · simp only [map_add, LinearMap.add_apply]; simp; abel
  · simp
  · simp

theorem kara_one (a : ℕ → M) (b : ℕ → N) : ∀ h, kara μ 1 a b h = conv μ 1 a b h := by
  intro h
  rw [conv_eq_cv]
  simp only [kara, cv, Finset.sum_range_succ, Finset.sum_range_zero, zero_add]
  rcases h with _ | h <;> simp

theorem kara_add_four (d : ℕ) (a : ℕ → M) (b : ℕ → N) (k : ℕ) :
    kara μ (d + 4) a b k =
      kara μ ((d + 5) / 2) a b k
        + (if 2 * ((d + 5) / 2) ≤ k then
            kara μ (d + 4 - (d + 5) / 2) (fun i => a ((d + 5) / 2 + i))
              (fun i => b ((d + 5) / 2 + i)) (k - 2 * ((d + 5) / 2)) else 0)
        + (if (d + 5) / 2 ≤ k then
            kara μ ((d + 5) / 2)
                (fun i => a i + if i < d + 4 - (d + 5) / 2 then a ((d + 5) / 2 + i) else 0)
                (fun i => b i + if i < d + 4 - (d + 5) / 2 then b ((d + 5) / 2 + i) else 0)
                (k - (d + 5) / 2)
              - kara μ ((d + 5) / 2) a b (k - (d + 5) / 2)
              - kara μ (d + 4 - (d + 5) / 2) (fun i => a ((d + 5) / 2 + i))
                  (fun i => b ((d + 5) / 2 + i)) (k - (d + 5) / 2)
          else 0) := by
  rw [kara]

/-- **L-K3.** The recursive `karatsuba` is the schoolbook convolution for every
`d ≥ 1`: the split at `h = ⌈d/2⌉` recombines the low, high and padded-sum
products as `mid − low − high` and places them at offsets `0`, `2h` and `h`.
The zero of `kara` beyond `2(d - h) - 1` is the absent `high.get(i)` of
production.

Production path: `karatsuba` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`), its arms `1`, `2`, `3` and the
recursive arm `_`.

Refinement anchors: `karatsuba_matches_schoolbook_convolution` (`d = 4` and
`d = 5`, both recursion shapes) in the test module of
`crates/gf2-core/src/field/panel_gemm.rs`, and
`recursive_karatsuba_degree_matches_generic` and
`base_product_count_is_karatsuba_recurrence` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`. -/
theorem kara_eq_conv : ∀ d ≥ 1, ∀ (a : ℕ → M) (b : ℕ → N) h, kara μ d a b h = conv μ d a b h := by
  intro d
  induction d using Nat.strong_induction_on with
  | _ D ih =>
  intro hD a b k
  rcases D with _ | _ | _ | _ | d
  · omega
  · exact kara_one μ a b k
  · exact kara_two μ a b k
  · exact kara_three μ a b k
  rw [show d + 1 + 1 + 1 + 1 = d + 4 by omega, kara_add_four]
  set h := (d + 5) / 2 with hh
  set e := d + 4 - h with he
  have hh4 : h < d + 4 := by omega
  have he4 : e < d + 4 := by omega
  have heh : e ≤ h := by omega
  have hD' : d + 4 = h + e := by omega
  have ih' : ∀ m < d + 4, 1 ≤ m → ∀ (a : ℕ → M) (b : ℕ → N) j,
      kara μ m a b j = cv μ m m a b j := fun m hm h1 a b j => by
    rw [ih m (by omega) h1, conv_eq_cv]
  set a' : ℕ → M := fun i => a (h + i)
  set b' : ℕ → N := fun i => b (h + i)
  set ab : ℕ → M := fun i => if i < e then a (h + i) else 0
  set bb : ℕ → N := fun i => if i < e then b (h + i) else 0
  have hmid : ∀ j, kara μ h (fun i => a i + ab i) (fun i => b i + bb i) j
      - kara μ h a b j - kara μ e a' b' j = cv μ h e a b' j + cv μ e h a' b j := by
    intro j
    rw [ih' h hh4 (by omega), ih' h hh4 (by omega), ih' e he4 (by omega),
      cv_add_left, cv_add_right, cv_add_right]
    have h1 : cv μ h h a bb j = cv μ h e a b' j := by
      rw [cv_tail_right μ h heh a bb (fun i hi => by simp [bb, show ¬ i < e by omega])]
      exact cv_congr μ (fun _ _ => rfl) (fun i hi => by simp [bb, b', hi]) j
    have h2 : cv μ h h ab b j = cv μ e h a' b j := by
      rw [cv_tail_left μ heh h ab b (fun i hi => by simp [ab, show ¬ i < e by omega])]
      exact cv_congr μ (fun i hi => by simp [ab, a', hi]) (fun _ _ => rfl) j
    have h3 : cv μ h h ab bb j = cv μ e e a' b' j := by
      rw [cv_tail_left μ heh h ab bb (fun i hi => by simp [ab, show ¬ i < e by omega]),
        cv_tail_right μ e heh ab bb (fun i hi => by simp [bb, show ¬ i < e by omega])]
      exact cv_congr μ (fun i hi => by simp [ab, a', hi]) (fun i hi => by simp [bb, b', hi]) j
    rw [h1, h2, h3]
    abel
  rw [hmid, ih' h hh4 (by omega), ih' e he4 (by omega), conv_eq_cv, hD',
    cv_split_left, cv_split_right, cv_split_right]
  have hsub : k - h - h = k - 2 * h := by omega
  split_ifs with h1 h2 h3 h3 <;> first | omega | (try rw [hsub]); abel

/-- **REQ-02 as stated: the scalar instance.** `kara` at the ring product of
`B` gives the coefficients of the polynomial product.

Refinement anchors: those of `kara_eq_conv`. -/
theorem kara_coeff_mul (d : ℕ) (hd : 1 ≤ d) (a b : B[X])
    (ha : a.degree < d) (hb : b.degree < d) :
    ∀ h, kara (LinearMap.mul B B) d a.coeff b.coeff h = (a * b).coeff h := by
  intro h
  rw [kara_eq_conv _ d hd, conv, coeff_mul]
  refine Finset.sum_filter_of_ne fun st _ hne => ?_
  simp only [LinearMap.mul_apply'] at hne
  have hz : ∀ p : B[X], p.degree < d → ∀ n, d ≤ n → p.coeff n = 0 := fun p hp n hn =>
    coeff_eq_zero_of_degree_lt (lt_of_lt_of_le hp (by exact_mod_cast hn))
  constructor
  · by_contra hs
    exact hne (by rw [hz a ha _ (by omega), zero_mul])
  · by_contra ht
    exact hne (by rw [hz b hb _ (by omega), mul_zero])

end Karatsuba

/-! ## L-E — Evaluation and interpolation -/

section Interpolation

variable {d : ℕ}

/-- Finite column `j` of the interpolation matrix `W`: the coefficient of `t^h`
in the Lagrange basis polynomial `L_j` of the `q = 2d - 2` finite points. -/
def W (x : Fin (2 * d - 2) → B) (h : ℕ) (j : Fin (2 * d - 2)) : B :=
  (Lagrange.basis Finset.univ x j).coeff h

/-- Column `q` of `W`, the point at infinity: `-∑ⱼ x_j^q L_j` in rows `h < q`
and `1` in row `q`. -/
def Winf (x : Fin (2 * d - 2) → B) (h : ℕ) : B :=
  if h < 2 * d - 2 then -∑ j, x j ^ (2 * d - 2) * W x h j
  else if h = 2 * d - 2 then 1 else 0

/-- **L-E1.** The production guard yields distinct points: when no `i` with
`0 < i < q` casts to zero in `B`, the points `j · 1_B`, `j < q`, are pairwise
distinct. By `CharP.cast_eq_zero_iff` the guard is `p ≥ q` in characteristic `p`.

Production path: `has_evaluation_points` and the point loop of
`EvaluationPlan::new` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`).

Refinement anchors: `insufficient_prime_points_keep_karatsuba_and_reject_forced_evaluation`
and `characteristic_two_supplies_exactly_two_finite_points` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`, and
`evaluation_plan_satisfies_interpolation_identity` in the test module of
`crates/gf2-core/src/field/panel_gemm.rs`, whose `inv().expect` fails on
coincident points. -/
theorem points_injective (q : ℕ)
    (hguard : ∀ i : ℕ, 0 < i → i < q → (i : B) ≠ 0) :
    Function.Injective (fun j : Fin q => ((j : ℕ) : B)) := by
  have key : ∀ i j : Fin q, (i : ℕ) < j → ((i : ℕ) : B) ≠ ((j : ℕ) : B) := by
    intro i j hij heq
    have hcast : (((j : ℕ) - i : ℕ) : B) = 0 := by
      rw [Nat.cast_sub hij.le, heq, sub_self]
    exact hguard _ (by omega) (by omega) hcast
  intro i j hij
  rcases lt_trichotomy (i : ℕ) j with h | h | h
  · exact absurd hij (key i j h)
  · exact Fin.ext h
  · exact absurd hij.symm (key j i h)

/-- **L-E2, REQ-03 as stated.** Interpolating the pointwise products at
`q = 2d - 2` distinct finite points and at infinity gives the coefficients of
`a * b`.

Production path: `interpolation_matrix`, called by `EvaluationPlan::new`, and
`evaluation_product` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`). That `interpolation_matrix`
builds `W` and `Winf` is gap G-08 of the sketch.

Refinement anchors: `evaluation_plan_satisfies_interpolation_identity` in the
test module of `crates/gf2-core/src/field/panel_gemm.rs`, whose first
assertion applies the unfolded matrix of `interpolation_matrix` to the point
products; `both_algorithms_share_the_panel_contract` and
`reused_evaluation_workspace_tracks_runtime_modulus_changes` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`. -/
theorem interp_coeff_mul (d : ℕ) (hd : 1 ≤ d) (x : Fin (2 * d - 2) → B)
    (hx : Function.Injective x) (a b : B[X]) (ha : a.degree < d) (hb : b.degree < d) :
    ∀ h < 2 * d - 1,
      ∑ j, W x h j * (a.eval (x j) * b.eval (x j))
        + Winf x h * (a.coeff (d - 1) * b.coeff (d - 1)) = (a * b).coeff h := by
  intro h hh
  have hna : a.natDegree ≤ d - 1 :=
    Nat.le_sub_one_of_lt (natDegree_lt_of_degree_lt (by omega) ha)
  have hnb : b.natDegree ≤ d - 1 :=
    Nat.le_sub_one_of_lt (natDegree_lt_of_degree_lt (by omega) hb)
  set c := a * b with hc
  have hcn : c.natDegree ≤ (2 * d - 2) := natDegree_mul_le.trans (by omega)
  have hcq : c.coeff (2 * d - 2) = a.coeff (d - 1) * b.coeff (d - 1) := by
    rw [show (2 * d - 2) = (d - 1) + (d - 1) by omega]
    exact coeff_mul_add_eq_of_natDegree_le hna hnb
  set g := c - C (c.coeff (2 * d - 2)) * X ^ (2 * d - 2) with hg
  have hgdeg : g.degree < (Finset.univ : Finset (Fin (2 * d - 2))).card := by
    rw [Finset.card_univ, Fintype.card_fin]
    refine (degree_lt_iff_coeff_zero _ _).mpr fun m hm => ?_
    rw [hg, coeff_sub, coeff_C_mul, coeff_X_pow]
    rcases Nat.eq_or_lt_of_le hm with rfl | hlt
    · simp
    · rw [coeff_eq_zero_of_natDegree_lt (lt_of_le_of_lt hcn hlt), ite_eq_right (by omega)]
      simp
  have hinterp := Lagrange.eq_interpolate (s := Finset.univ) (v := x) hx.injOn hgdeg
  have hgcoeff : g.coeff h = ∑ j, (a.eval (x j) * b.eval (x j) - c.coeff (2 * d - 2) * x j ^ (2 * d - 2)) * W x h j := by
    conv_lhs => rw [hinterp]
    rw [Lagrange.interpolate_apply, finsetSum_coeff]
    refine Finset.sum_congr rfl fun j _ => ?_
    rw [coeff_C_mul, W, hg]
    simp only [eval_sub, eval_mul, eval_C, eval_pow, eval_X]
    rw [hc, eval_mul]
  rcases Nat.lt_or_ge h (2 * d - 2) with hlt | hge
  · have hcg : c.coeff h = g.coeff h := by
      rw [hg, coeff_sub, coeff_C_mul, coeff_X_pow, ite_eq_right (by omega), mul_zero, sub_zero]
    rw [hcg, hgcoeff, Winf, ite_eq_left hlt, ← hcq]
    have hrw : ∀ j, (a.eval (x j) * b.eval (x j) - c.coeff (2 * d - 2) * x j ^ (2 * d - 2)) * W x h j
        = W x h j * (a.eval (x j) * b.eval (x j)) - (x j ^ (2 * d - 2) * W x h j) * c.coeff (2 * d - 2) :=
      fun j => by ring
    simp only [hrw, Finset.sum_sub_distrib, neg_mul, Finset.sum_mul]
    ring
  · have hhq : h = (2 * d - 2) := by omega
    subst hhq
    have hW : ∀ j, W x (2 * d - 2) j = 0 := by
      intro j
      rw [W]
      refine coeff_eq_zero_of_natDegree_lt ?_
      rw [Lagrange.natDegree_basis hx.injOn (Finset.mem_univ j), Finset.card_univ,
        Fintype.card_fin]
      have := j.isLt
      omega
    simp only [hW, zero_mul, Finset.sum_const_zero, zero_add, Winf, lt_irrefl, ite_false,
      ite_true, one_mul]
    exact hcq.symm

end Interpolation

/-! ## L-F — The fold -/

section Fold

variable {f : B[X]}

/-- **L-F1, REQ-04 as stated.** The route's output, the low coefficients of the
folded polynomial product, is `vmul f (red f a) (red f b)`.

Production path: `fold` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`), which for `high` from `2d - 2`
down to `d` adds `-f_i · C_high` to `C_{high-d+i}`: `foldDown f (d - 1)` entry
by entry.

Refinement anchors: `fold_matches_reference_reduction` in the test module of
`crates/gf2-core/src/field/panel_gemm.rs`, which compares `fold` entrywise
against `FieldPoly::div_rem`; `from_coefficients_requires_the_relative_degree`
and every `*_matches_generic` test in
`crates/gf2-core/tests/extension_gemm_conformance.rs`. -/
theorem fold_coeff_mul (hf : f.Monic) (hr : 0 < f.natDegree) (a b : B[X])
    (ha : a.degree < f.natDegree) (hb : b.degree < f.natDegree) :
    (fun i : Fin f.natDegree => (foldDown f (f.natDegree - 1) (a * b)).coeff i)
      = vmul f (red f a) (red f b) := by
  have hna := natDegree_lt_of_degree_lt hr ha
  have hnb := natDegree_lt_of_degree_lt hr hb
  have hdeg : (a * b).degree < ((f.natDegree + (f.natDegree - 1) : ℕ) : WithBot ℕ) :=
    degree_lt_of_natDegree_lt (lt_of_le_of_lt natDegree_mul_le (by omega))
  rw [← red_mul hf, foldDown_eq_modByMonic hf _ _ hdeg]
  rfl

/-- **L-F2.** The fold is linear on polynomials of degree below `2r - 1`, so
folding the interpolation rows first is sound.

Production path: `fold` applied to the rows of `W` in `EvaluationPlan::new`
(`crates/gf2-core/src/field/panel_gemm.rs`), forming the cached recombination
matrix.

Refinement anchors: the linearity case of `fold_matches_reference_reduction`
and the second assertion of `evaluation_plan_satisfies_interpolation_identity`
in the test module of `crates/gf2-core/src/field/panel_gemm.rs`. -/
theorem foldDown_linear {ι : Type*} (hf : f.Monic) (s : Finset ι) (w : ι → B) (p : ι → B[X])
    (hp : ∀ j ∈ s, (p j).degree < (2 * f.natDegree - 1 : ℕ)) :
    foldDown f (f.natDegree - 1) (∑ j ∈ s, w j • p j)
      = ∑ j ∈ s, w j • foldDown f (f.natDegree - 1) (p j) := by
  have hn : (2 * f.natDegree - 1 : ℕ) = f.natDegree + (f.natDegree - 1) := by omega
  have hsum : (∑ j ∈ s, w j • p j).degree < ((f.natDegree + (f.natDegree - 1) : ℕ) : WithBot ℕ) := by
    rw [← hn]
    refine (degree_lt_iff_coeff_zero _ _).mpr fun m hm => ?_
    rw [finsetSum_coeff]
    refine Finset.sum_eq_zero fun j hj => ?_
    rw [coeff_smul, (degree_lt_iff_coeff_zero _ _).mp (hp j hj) m hm, smul_zero]
  calc foldDown f (f.natDegree - 1) (∑ j ∈ s, w j • p j)
      = (∑ j ∈ s, w j • p j) %ₘ f := foldDown_eq_modByMonic hf _ _ hsum
    _ = ∑ j ∈ s, w j • (p j %ₘ f) := by
        simp only [← modByMonicHom_apply, map_sum, map_smul]
    _ = ∑ j ∈ s, w j • foldDown f (f.natDegree - 1) (p j) :=
        Finset.sum_congr rfl fun j hj => by
          rw [foldDown_eq_modByMonic hf _ _ (by rw [← hn]; exact hp j hj)]

end Fold

/-! ## L-D — Delayed reduction -/

section Delayed

variable {f : B[X]} {ι : Type*}

theorem natDegree_pad_mul_lt (hr : 0 < f.natDegree) (x y : Fin f.natDegree → B) :
    (pad f x * pad f y).natDegree < 2 * f.natDegree - 1 := by
  have hx := natDegree_pad_lt hr x
  have hy := natDegree_pad_lt hr y
  exact lt_of_le_of_lt natDegree_mul_le (by omega)

theorem coeff_sum_pad_mul_eq_zero (hr : 0 < f.natDegree) (s : Finset ι)
    (x y : ι → Fin f.natDegree → B) {n : ℕ} (hn : 2 * f.natDegree - 1 ≤ n) :
    (∑ k ∈ s, pad f (x k) * pad f (y k)).coeff n = 0 := by
  rw [finsetSum_coeff]
  exact Finset.sum_eq_zero fun k _ =>
    coeff_eq_zero_of_natDegree_lt (lt_of_lt_of_le (natDegree_pad_mul_lt hr _ _) hn)

/-- **L-D1, REQ-04 as stated.** Folding a sum of unreduced products equals the
sum of the reduced products.

Production path: `ConstQuotient`'s `mul_product_sum_wide`, the slot sums of
`AddAssign` on `ConstQuotientWide`, and `ConstQuotientWide::reduce`
(`crates/gf2-core/src/gfpn/quotient.rs`).

Refinement anchors: `const_quotient_p62_chunk_boundaries` and
`const_quotient_linear_algebra_matches_reduced_reference` in the test module of
`crates/gf2-core/src/gfpn/quotient.rs`. -/
theorem red_sum_mul (_hf : f.Monic) (s : Finset ι) (x y : ι → Fin f.natDegree → B) :
    red f (∑ k ∈ s, pad f (x k) * pad f (y k)) = ∑ k ∈ s, vmul f (x k) (y k) := by
  funext i
  simp only [red, vmul, Finset.sum_apply, ← modByMonicHom_apply, map_sum, finsetSum_coeff]

/-- **L-D2.** The production shape when `κ_B ≥ R`: slots holding the unreduced
convolution coefficients under a base map `ρ` meeting the product-sum contract,
then folded over offsets `R - 2, …, 0`, give the sum of reduced products.

Production path: `ConstQuotientWide::product`, `AddAssign` and
`ConstQuotientWide::reduce`, which reduces each slot with the base's
`reduce_product_sum_wide` and folds (`crates/gf2-core/src/gfpn/quotient.rs`).
The slot contract `hρ` is hypothesis G-07 of the sketch.

Refinement anchors: `const_quotient_wide_preserves_raw_base_products` (slot
contents), `const_quotient_p62_chunk_boundaries` and
`const_quotient_wide_canonical_and_product_sum_pairings` in the test module of
`crates/gf2-core/src/gfpn/quotient.rs`. -/
theorem wide_reduce_eq {W : Type*} (hf : f.Monic) (hr : 0 < f.natDegree) (s : Finset ι)
    (x y : ι → Fin f.natDegree → B)
    (w : ℕ → W) (ρ : W → B)
    (hρ : ∀ h, ρ (w h) = (∑ k ∈ s, pad f (x k) * pad f (y k)).coeff h) :
    (fun i : Fin f.natDegree =>
        (foldDown f (f.natDegree - 1) (ofCoeffs (2 * f.natDegree - 1) (ρ ∘ w))).coeff i)
      = ∑ k ∈ s, vmul f (x k) (y k) := by
  have hS : ofCoeffs (2 * f.natDegree - 1) (ρ ∘ w) = ∑ k ∈ s, pad f (x k) * pad f (y k) := by
    refine Polynomial.ext fun n => ?_
    rw [coeff_ofCoeffs]
    split_ifs with hn
    · exact hρ n
    · exact (coeff_sum_pad_mul_eq_zero hr s x y (by omega)).symm
  have hdeg : (∑ k ∈ s, pad f (x k) * pad f (y k)).degree
      < ((f.natDegree + (f.natDegree - 1) : ℕ) : WithBot ℕ) :=
    (degree_lt_iff_coeff_zero _ _).mpr fun n hn => coeff_sum_pad_mul_eq_zero hr s x y (by omega)
  rw [hS, foldDown_eq_modByMonic hf _ _ hdeg, ← red_sum_mul hf]
  rfl

/-- **L-D4.** The fallback when `κ_B < R`: slots holding the coefficients of a
sum of already reduced vectors fold to that sum. Production instantiates
`z k = vmul f (x k) (y k)` with one product per chunk.

Production path: `mul_to_wide` and `mul_product_sum_wide` returning `to_wide` of
the reduced product, and `reduce_product_sum_wide` delegating to `reduce_wide`
before the fold (`crates/gf2-core/src/gfpn/quotient.rs`). The slot contract
`hρ'` is the base pairing `reduce_wide (to_wide x) = x`.

Refinement anchors: `const_quotient_small_base_budget_uses_reduced_products` and
`const_quotient_wide_canonical_and_product_sum_pairings` in the test module of
`crates/gf2-core/src/gfpn/quotient.rs`. -/
theorem wide_reduce_reduced {W : Type*} (hf : f.Monic) (hr : 0 < f.natDegree) (s : Finset ι)
    (z : ι → Fin f.natDegree → B) (w : ℕ → W) (ρ : W → B)
    (hρ' : ∀ h, ρ (w h) = (∑ k ∈ s, pad f (z k)).coeff h) :
    (fun i : Fin f.natDegree =>
        (foldDown f (f.natDegree - 1) (ofCoeffs (2 * f.natDegree - 1) (ρ ∘ w))).coeff i)
      = ∑ k ∈ s, z k := by
  have hpad : ∑ k ∈ s, pad f (z k) = pad f (∑ k ∈ s, z k) := by
    refine Polynomial.ext fun n => ?_
    rw [finsetSum_coeff, coeff_pad]
    split_ifs with hn
    · simp [coeff_pad, hn, Finset.sum_apply]
    · simp [coeff_pad, hn]
  have hS : ofCoeffs (2 * f.natDegree - 1) (ρ ∘ w) = pad f (∑ k ∈ s, z k) := by
    refine Polynomial.ext fun n => ?_
    rw [coeff_ofCoeffs]
    split_ifs with hn
    · simp only [Function.comp_apply]; rw [hρ', hpad]
    · rw [coeff_pad, dite_eq_right (by omega)]
  have hdeg : (pad f (∑ k ∈ s, z k)).degree
      < ((f.natDegree + (f.natDegree - 1) : ℕ) : WithBot ℕ) :=
    lt_of_lt_of_le (degree_pad_lt _) (by exact_mod_cast Nat.le_add_right _ _)
  rw [hS, foldDown_eq_modByMonic hf _ _ hdeg]
  funext i
  have := congrFun (red_pad hf (∑ k ∈ s, z k)) i
  rw [red] at this
  exact this

theorem chunked_sum_aux {G : Type*} [AddCommMonoid G] (n K : ℕ) (g : ℕ → G) :
    ∀ m, ∑ c ∈ Finset.range m, ∑ k ∈ Finset.Ico (c * K) (min n ((c + 1) * K)), g k
      = ∑ k ∈ Finset.Ico 0 (min n (m * K)), g k := by
  intro m
  induction m with
  | zero => simp
  | succ m ih =>
    rw [Finset.sum_range_succ, ih]
    rcases Nat.lt_or_ge n (m * K) with hlt | hge
    · have h1 : min n (m * K) = n := by omega
      have h2 : min n ((m + 1) * K) = n :=
        min_eq_left (le_trans hlt.le (Nat.mul_le_mul_right K (Nat.le_succ m)))
      rw [h1, h2, Finset.Ico_eq_empty_of_le (show n ≤ m * K by omega), Finset.sum_empty,
        add_zero]
    · have h1 : min n (m * K) = m * K := by omega
      rw [h1]
      exact Finset.sum_Ico_consecutive _ (Nat.zero_le _)
        (le_min hge (Nat.mul_le_mul_right _ (by omega)))

/-- **L-D3.** Chunking: summing per-chunk results over consecutive chunks of at
most `K` indices equals the whole sum.

Production path: `dot_product_slices` (`crates/gf2-core/src/field/vec.rs`),
which reduces once per chunk of at most `max_unreduced_additions` products and
sums the chunk results in `E`.

Refinement anchors: `const_quotient_p62_chunk_boundaries` (lengths `κ - 1`,
`κ`, `κ + 1`) and `const_quotient_linear_algebra_matches_reduced_reference` in
the test module of `crates/gf2-core/src/gfpn/quotient.rs`. -/
theorem chunked_sum (n K : ℕ) (hK : 0 < K) (g : ℕ → (Fin f.natDegree → B)) :
    ∑ c ∈ Finset.range ((n + K - 1) / K), ∑ k ∈ Finset.Ico (c*K) (min n ((c+1)*K)), g k
      = ∑ k ∈ Finset.range n, g k := by
  rw [chunked_sum_aux, Finset.range_eq_Ico]
  have := Nat.lt_div_mul_add (a := n + K - 1) hK
  congr 2
  omega

end Delayed

/-! ## L-M — Lift to matrices -/

section Lift

variable {M N P : Type*} [AddCommGroup M] [Module B M] [AddCommGroup N] [Module B N]
  [AddCommGroup P] [Module B P] (μ : M →ₗ[B] N →ₗ[B] P)

/-- Evaluation of a coefficient panel at finite point `j`: `∑_{s<d} x_j^s • a_s`,
the `evaluate` step of `evaluation_product`. -/
def ev {d : ℕ} (x : Fin (2 * d - 2) → B) (j : Fin (2 * d - 2)) (a : ℕ → M) : M :=
  ∑ s ∈ range d, x j ^ s • a s

/-- **L-M1.** The evaluation route over a bilinear product: interpolating the
point products `μ (ev a) (ev b)` and the product of the top panels gives the
schoolbook convolution. It reduces to L-E2 on monomials.

Production path: `evaluate`, `base_product` and the recombination loop of
`evaluation_product` in `gf2_core::field::panel_gemm`
(`crates/gf2-core/src/field/panel_gemm.rs`).

Refinement anchors: `evaluation_plan_satisfies_interpolation_identity` in the
test module of `crates/gf2-core/src/field/panel_gemm.rs`;
`both_algorithms_share_the_panel_contract` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`;
`fused_algorithms_match_for_quartic_and_insufficient_prime_points` and
`both_fused_algorithms_fold_over_the_immediate_extension_base` in
`crates/gf2-core/tests/fused_panel_conformance.rs`. -/
theorem interp_bilinear {d : ℕ} {x : Fin (2 * d - 2) → B} (hx : Function.Injective x)
    (a : ℕ → M) (b : ℕ → N) :
    ∀ h < 2*d-1,
      ∑ j, W x h j • μ (ev x j a) (ev x j b) + Winf x h • μ (a (d-1)) (b (d-1))
        = conv μ d a b h := by
  intro h hh
  have hd : 1 ≤ d := by omega
  have hsc : ∀ s ∈ range d, ∀ t ∈ range d,
      (if s + t = h then μ (a s) (b t) else 0)
        = (∑ j, W x h j * (x j ^ s * x j ^ t)) • μ (a s) (b t)
          + (Winf x h * ((X ^ s : B[X]).coeff (d - 1) * (X ^ t : B[X]).coeff (d - 1)))
            • μ (a s) (b t) := by
    intro s hs t ht
    have hdeg : ∀ u ∈ range d, (X ^ u : B[X]).degree < d := fun u hu => by
      rw [degree_X_pow]; exact_mod_cast mem_range.mp hu
    have key := interp_coeff_mul d hd x hx (X ^ s) (X ^ t) (hdeg s hs) (hdeg t ht) h hh
    simp only [eval_pow, eval_X] at key
    rw [← add_smul, key, ← pow_add, coeff_X_pow]
    split_ifs <;> first | omega | simp
  rw [conv_eq_cv, cv,
    Finset.sum_congr rfl fun s hs => Finset.sum_congr rfl fun t ht => hsc s hs t ht]
  simp only [Finset.sum_add_distrib]
  congr 1
  · have hl : ∀ j, W x h j • μ (ev x j a) (ev x j b)
        = ∑ s ∈ range d, ∑ t ∈ range d, (W x h j * (x j ^ s * x j ^ t)) • μ (a s) (b t) := by
      intro j
      simp only [ev, map_sum, map_smul, LinearMap.sum_apply, LinearMap.smul_apply,
        Finset.smul_sum, smul_smul]
      rw [Finset.sum_comm]
      refine Finset.sum_congr rfl fun s _ => Finset.sum_congr rfl fun t _ => ?_
      congr 1
      ring
    simp only [hl, Finset.sum_smul]
    exact Finset.sum_comm.trans (Finset.sum_congr rfl fun s _ => Finset.sum_comm)
  · have hmem : d - 1 ∈ range d := mem_range.mpr (by omega)
    rw [Finset.sum_eq_single_of_mem (d - 1) hmem fun s _ hs =>
      Finset.sum_eq_zero fun t _ => by simp [coeff_X_pow, Ne.symm hs]]
    rw [Finset.sum_eq_single_of_mem (d - 1) hmem fun t _ ht => by
      simp [coeff_X_pow, Ne.symm ht]]
    simp [coeff_X_pow]

variable {m k n : ℕ}

/-- Matrix multiplication over `B` as a bilinear map. -/
def μmat : Matrix (Fin m) (Fin k) B →ₗ[B] Matrix (Fin k) (Fin n) B →ₗ[B] Matrix (Fin m) (Fin n) B :=
  LinearMap.mk₂ B (fun X Y => X * Y) (fun X X' Y => Matrix.add_mul X X' Y)
    (fun c X Y => Matrix.smul_mul c X Y) (fun X Y Y' => Matrix.mul_add X Y Y')
    (fun c X Y => Matrix.mul_smul X c Y)

/-- The coefficient panel `s` of a matrix of stored vectors, zero for `s ≥ r`. -/
def panels {m' n' r : ℕ} (A : Fin m' → Fin n' → Fin r → B) (s : ℕ) : Matrix (Fin m') (Fin n') B :=
  fun i l => extend (A i l) s

/-- **L-M2.** The cell identity: entry `(i, j)` of the folded coefficient
matrices of the panel product is the generic route's cell `∑_l vmul (A i l) (B l j)`.
Composed with `kara_eq_conv` or `interp_bilinear` it covers both algorithms.

Production path: `panel_gemm` (`panel_gemm_with_observations`), `gather` and
`offer` in `gf2_core::field::panel_gemm` (`crates/gf2-core/src/field/panel_gemm.rs`),
reached from the `*_with_panel_threshold` entries of
`crates/gf2-core/src/field/matrix.rs`. Each base product is assumed to return
the matrix product over `B` (register row A-09 of the sketch).

Refinement anchors: every `*_matches_generic` test, `nested_towers_match_generic`,
`quotient_over_extension_base_matches_generic`, `runtime_quotient_matches_generic`,
`runtime_quotient_over_runtime_base_matches_generic` and
`relative_degree_one_delegates_to_base` in
`crates/gf2-core/tests/extension_gemm_conformance.rs`;
`forced_generic_scalar_pairs_match_panels` in
`crates/gf2-core/tests/fused_panel_conformance.rs`. -/
theorem panel_cell {f : B[X]} (hf : f.Monic) (hr : 0 < f.natDegree)
    (A : Fin m → Fin k → Fin f.natDegree → B) (Bm : Fin k → Fin n → Fin f.natDegree → B)
    (i : Fin m) (j : Fin n) :
    (fun c : Fin f.natDegree => (foldDown f (f.natDegree - 1)
        (ofCoeffs (2 * f.natDegree - 1)
          (fun h => conv μmat f.natDegree (panels A) (panels Bm) h i j))).coeff c)
      = ∑ l, vmul f (A i l) (Bm l j) := by
  classical
  have hw : ∀ h, id (conv μmat f.natDegree (panels A) (panels Bm) h i j)
      = (∑ l, pad f (A i l) * pad f (Bm l j)).coeff h := by
    intro h
    simp only [id, conv, Matrix.sum_apply, μmat, LinearMap.mk₂_apply, Matrix.mul_apply,
      panels, finsetSum_coeff, coeff_mul, coeff_pad]
    rw [Finset.sum_comm]
    refine Finset.sum_congr rfl fun l _ => ?_
    refine Finset.sum_filter_of_ne fun st _ hne => ?_
    simp only [extend] at hne
    constructor
    · by_contra hs; exact hne (by rw [dite_eq_right hs, zero_mul])
    · by_contra ht; exact hne (by rw [dite_eq_right ht, mul_zero])
  exact wide_reduce_eq hf hr Finset.univ (fun l => A i l) (fun l => Bm l j)
    (fun h => conv μmat f.natDegree (panels A) (panels Bm) h i j) id hw

end Lift

end PanelProduct
