/-
  Gf2Core.Proofs.BchDistanceBound — obligation O-6 (issue 501cf341): the classical BCH bound
  at the witnessed run. A nonzero multiple of the generator of degree below `n` has at least
  `reportedBound T` nonzero coefficients, which is the minimum-distance claim of
  `BchDistanceBound::minimum_distance_lower_bound` (`crates/gf2-coding/src/bch/spec.rs`).
  Production path, refinement anchors, assumptions-register rows and proof-route notes:
  section O-6 of `.jit/docs/501cf341-bch-bound-vandermonde-proof/proof-sketch.md`, which
  extends `.jit/docs/64fd3afd/proof-sketch.md`.

  Binding mode: abstract model plus refinement. The model is O-4's (`Gf2Core.Proofs.BchGenerator`)
  and O-5's (`Gf2Core.Proofs.BchSystematicEncoding`); this module adds no definition. The
  extracted `witness_longest_run` is bound to `witnessedRun` and `reportedBound` by
  `Gf2Coding.Proofs.BchWitnessRun`, which composes its refinement theorem with
  `reportedBound_le_weight` below.

  The Vandermonde step is Mathlib's `Matrix.eq_zero_of_forall_pow_sum_mul_pow_eq_zero`
  (L6.1), applied once in `eq_zero_of_consecutive_roots`.

  Axiom footprint: this module declares no axiom and contains no `sorry`.
-/
import Mathlib.LinearAlgebra.Vandermonde
import Mathlib.InformationTheory.Hamming
import Gf2Core.Proofs.BchSystematicEncoding

set_option linter.unusedSectionVars false

noncomputable section

attribute [local instance 0] Classical.propDecidable

namespace BchDistanceBound

open Polynomial BchGenerator BchSystematicEncoding

variable (B : Type*) {E : Type*} [Field B] [Field E] [Algebra B E] [Finite E]
variable {n : ℕ} [NeZero n] {α : E}

/-- Evaluation as the sum over the support. -/
theorem aeval_eq_sum_support (c : B[X]) (x : E) :
    aeval x c = ∑ s ∈ c.support, algebraMap B E (c.coeff s) * x ^ s := by
  rw [aeval_def, eval₂_eq_sum, Polynomial.sum_def]

/-- **L6.2 (BCH bound, consecutive-root form).** A polynomial of degree below `n` that vanishes
at `m` consecutive powers of `α` and has at most `m` nonzero coefficients is zero.

Writing the support as `s₀ < … `, the hypotheses at `α ^ (b + i)` for `i` below the weight read
`∑ⱼ vⱼ fⱼ ^ i = 0` with `fⱼ = α ^ sⱼ` and `vⱼ = ι(c_{sⱼ}) α ^ (b sⱼ)`. The `fⱼ` are distinct
because `α` is a primitive `n`-th root and every `sⱼ < n`, so the Vandermonde step gives `v = 0`.

Refinement anchor: `the_witnessed_bound_admits_no_lighter_nonzero_codeword`
(`crates/gf2-coding/src/bch/spec.rs`), which decides the instance at `m = run`. -/
theorem eq_zero_of_consecutive_roots (hord : orderOf α = n) {c : B[X]}
    (hdeg : c.degree < n) (b : ZMod n) {m : ℕ}
    (hroots : ∀ i < m, Polynomial.aeval (alphaPow α (b + (i : ZMod n))) c = 0)
    (hwt : c.support.card ≤ m) : c = 0 := by
  by_contra hc
  set S := c.support with hS
  have hnat : c.natDegree < n := (natDegree_lt_iff_degree_lt hc).2 hdeg
  let e : S ≃ Fin S.card := S.equivFin
  let s : Fin S.card → ℕ := fun j => (e.symm j : ℕ)
  have hs_mem : ∀ j, s j ∈ S := fun j => (e.symm j).2
  have hs_lt : ∀ j, s j < n := fun j =>
    Finset.mem_range.1 (supp_subset_range hnat (hs_mem j))
  set β := alphaPow α b
  let f : Fin S.card → E := fun j => α ^ s j
  let v : Fin S.card → E := fun j => algebraMap B E (c.coeff (s j)) * β ^ s j
  have hf : Function.Injective f := by
    intro j k hjk
    have h := (isPrimitiveRoot hord).pow_inj (hs_lt j) (hs_lt k) hjk
    exact e.symm.injective (Subtype.ext h)
  have hfv : ∀ i : Fin S.card, ∑ j, v j * f j ^ (i : ℕ) = 0 := by
    intro i
    have h := hroots i (lt_of_lt_of_le i.2 hwt)
    rw [aeval_eq_sum_support, alphaPow_add hord, alphaPow_natCast hord,
      ← Finset.sum_coe_sort S, ← e.symm.sum_comp] at h
    rw [← h]
    refine Finset.sum_congr rfl fun j _ => ?_
    simp only [v, f, s]
    ring
  have hv := Matrix.eq_zero_of_forall_pow_sum_mul_pow_eq_zero hf hfv
  obtain ⟨s₀, hs₀⟩ := Polynomial.nonempty_support_iff.2 hc
  have h0 := congrFun hv (e ⟨s₀, hs₀⟩)
  simp only [v, s, Equiv.symm_apply_apply, Pi.zero_apply] at h0
  have hβ : β ≠ 0 := pow_ne_zero _ ((isPrimitiveRoot hord).ne_zero (NeZero.ne n))
  rcases mul_eq_zero.1 h0 with h | h
  · exact (mem_support_iff.1 hs₀) ((algebraMap B E).injective (h.trans (map_zero _).symm))
  · exact hβ (pow_eq_zero_iff'.1 h).1

variable {T : Finset (ZMod n)}

/-- **L6.3 (codewords vanish on `T`).** Every multiple of the generator vanishes at `α ^ j` for
every exponent `j` of the defining set.

Refinement anchors: `the_generator_vanishes_at_every_defining_set_root`
(`crates/gf2-coding/src/bch/spec.rs`) for the generator and `assert_encodes_a_codeword`
(`crates/gf2-coding/src/bch/encode.rs`) for divisibility of encoder output. -/
theorem aeval_alphaPow_of_generator_dvd (hord : orderOf α = n)
    (hq : Nat.Coprime (Nat.card B) n)
    (hclosed : ∀ j ∈ T, CyclotomicClosure.mu (Nat.card B) j ∈ T) {c : B[X]}
    (hc : generator B hq α T ∣ c) {j : ZMod n} (hj : j ∈ T) :
    Polynomial.aeval (alphaPow α j) c = 0 := by
  obtain ⟨h, rfl⟩ := hc
  rw [map_mul, aeval_generator_alphaPow B hord hq hclosed hj, zero_mul]

/-- **L6.4 (the witnessed run as consecutive roots).** Every codeword vanishes at
`witnessedRun T` consecutive powers of `α` from the witnessed start, with start `0` when
`T = ∅`, where the run is empty.

Refinement anchors: `assert_witnessed_run_is_maximal` (`crates/gf2-coding/src/bch/spec.rs`),
the presence assertion on every reported run, and
`a_designed_distance_of_one_yields_the_full_space_code` for the empty set. -/
theorem exists_consecutive_roots_witnessedRun (hord : orderOf α = n)
    (hq : Nat.Coprime (Nat.card B) n)
    (hclosed : ∀ j ∈ T, CyclotomicClosure.mu (Nat.card B) j ∈ T) {c : B[X]}
    (hc : generator B hq α T ∣ c) :
    ∃ b : ZMod n, ∀ i < witnessedRun T,
      Polynomial.aeval (alphaPow α (b + (i : ZMod n))) c = 0 := by
  cases hm : witnessedStart T with
  | none =>
      refine ⟨0, fun i hi => ?_⟩
      have h0 : T = ∅ := by
        by_contra h0
        by_cases hu : T = Finset.univ
        · rw [witnessedStart_univ T hu] at hm; cases hm
        · rw [witnessedStart_eq_bestStart T h0 hu] at hm; cases hm
      rw [witnessedRun_empty T h0] at hi
      omega
  | some m₀ =>
      exact ⟨(m₀ : ZMod n), fun i hi =>
        aeval_alphaPow_of_generator_dvd B hord hq hclosed hc (mem_of_lt_witnessedRun T hm hi)⟩

/-- **L6.5 (the public claim).** Every nonzero codeword has weight at least the reported bound,
on all three branches of `witness_longest_run`: on `T = ∅` it reads `1 ≤ wt(c)`, and on the full
set it says the code has no nonzero word.

Production path: `BchDistanceBound::minimum_distance_lower_bound`
(`crates/gf2-coding/src/bch/spec.rs`).

Refinement anchors: `the_witnessed_bound_admits_no_lighter_nonzero_codeword`
(`crates/gf2-coding/src/bch/spec.rs`), and for the full set
`a_full_defining_set_yields_the_zero_dimensional_code`, whose `k = 0` leaves no nonzero
word. -/
theorem reportedBound_le_weight (hord : orderOf α = n) (hq : Nat.Coprime (Nat.card B) n)
    (hclosed : ∀ j ∈ T, CyclotomicClosure.mu (Nat.card B) j ∈ T) {c : B[X]}
    (hc : generator B hq α T ∣ c) (hdeg : c.degree < n) (hne : c ≠ 0) :
    reportedBound T ≤ c.support.card := by
  obtain ⟨b, hb⟩ := exists_consecutive_roots_witnessedRun B hord hq hclosed hc
  by_contra hlt
  rw [reportedBound, not_le] at hlt
  exact hne (eq_zero_of_consecutive_roots B hord hdeg b hb (by omega))

/-- **L6.6 (designed distance).** For the consecutive flavors, whose seeds `b, …, b + δ - 2` lie
in `T` with `δ - 1 ≤ n`, every nonzero codeword has weight at least `δ`.

Refinement anchor: `bch_construction_contract` (`crates/gf2-coding/src/test_support.rs`), the
bound-reaches-`δ` assertion, over the corpus. -/
theorem designedDistance_le_weight (hord : orderOf α = n) (hq : Nat.Coprime (Nat.card B) n)
    (hclosed : ∀ j ∈ T, CyclotomicClosure.mu (Nat.card B) j ∈ T) (b : ZMod n) {d : ℕ}
    (hd : d - 1 ≤ n) (hseeds : ∀ i < d - 1, b + (i : ZMod n) ∈ T) {c : B[X]}
    (hc : generator B hq α T ∣ c) (hdeg : c.degree < n) (hne : c ≠ 0) :
    d ≤ c.support.card :=
  (le_reportedBound_of_consecutive T b hd hseeds).trans
    (reportedBound_le_weight B hord hq hclosed hc hdeg hne)

/-- **L6.6 (correction radius).** Every nonzero codeword has weight at least
`2 * correctionRadius T + 1`, so the reported radius is correctable.

Refinement anchor: `bch_construction_contract` (`crates/gf2-coding/src/test_support.rs`), the
radius assertion, over the corpus. -/
theorem two_mul_correctionRadius_add_one_le_weight (hord : orderOf α = n)
    (hq : Nat.Coprime (Nat.card B) n)
    (hclosed : ∀ j ∈ T, CyclotomicClosure.mu (Nat.card B) j ∈ T) {c : B[X]}
    (hc : generator B hq α T ∣ c) (hdeg : c.degree < n) (hne : c ≠ 0) :
    2 * correctionRadius T + 1 ≤ c.support.card :=
  (two_mul_correctionRadius_lt_reportedBound T).trans
    (reportedBound_le_weight B hord hq hclosed hc hdeg hne)

/-- The weight of a polynomial of degree below `n`, counted over the coordinates `Fin n`. -/
theorem card_support_eq_card_filter {d : B[X]} (hdeg : d.degree < n) :
    d.support.card = (Finset.univ.filter fun i : Fin n => d.coeff i ≠ 0).card := by
  symm
  refine Finset.card_bij (fun i _ => (i : ℕ)) (fun i hi => ?_)
    (fun i _ j _ h => Fin.ext h) (fun s hs => ?_)
  · exact mem_support_iff.2 (Finset.mem_filter.1 hi).2
  · have hlt : s < n := by
      by_contra hge
      exact mem_support_iff.1 hs (coeff_eq_zero_of_degree_lt
        (lt_of_lt_of_le hdeg (by exact_mod_cast Nat.not_lt.1 hge)))
    exact ⟨⟨s, hlt⟩, Finset.mem_filter.2 ⟨Finset.mem_univ _, mem_support_iff.1 hs⟩, rfl⟩

/-- **L6.7 (the bound on the encoder's user words).** Under every declared layout, two messages
that differ in some coordinate below `k` encode to user words at Hamming distance at least the
reported bound.

Production path: `BchCode::encode_systematic` and `BlockEncoder::encode_into`
(`crates/gf2-coding/src/bch/encode.rs`), bound to `encodeUser` by O-5.

Refinement anchors: `the_witnessed_bound_admits_no_lighter_nonzero_codeword`
(`crates/gf2-coding/src/bch/spec.rs`) with
`the_layout_mapping_is_a_bijection_placing_the_message_first` and
`every_declared_layout_round_trips_over_each_base_field`
(`crates/gf2-coding/src/bch/encode.rs`). -/
theorem reportedBound_le_hammingDist_encodeUser (hord : orderOf α = n)
    (hq : Nat.Coprime (Nat.card B) n)
    (hclosed : ∀ j ∈ T, CyclotomicClosure.mu (Nat.card B) j ∈ T) (L : Layout)
    {msg msg' : ℕ → B}
    (hdiff : ∃ u < n - (generator B hq α T).natDegree, msg u ≠ msg' u) :
    reportedBound T ≤ hammingDist
      (fun u : Fin n => encodeUser (generator B hq α T) L n msg u)
      (fun u : Fin n => encodeUser (generator B hq α T) L n msg' u) := by
  set g := generator B hq α T
  set k := n - g.natDegree
  have hk : k ≤ n := Nat.sub_le _ _
  obtain ⟨c, hgc, hdc, hcoeff, hmsg, -⟩ := encodeUser_generator hord hq hclosed L msg
  obtain ⟨c', hgc', hdc', hcoeff', hmsg', -⟩ := encodeUser_generator hord hq hclosed L msg'
  set d := c - c'
  have hdeg : d.degree < n := lt_of_le_of_lt (degree_sub_le _ _) (max_lt hdc hdc')
  have hcoord : ∀ u : Fin n, encodeUser g L n msg u - encodeUser g L n msg' u
      = d.coeff (Layout.equiv L hk u) := by
    intro u
    rw [hcoeff u u.2, hcoeff' u u.2, coeff_sub]
    rfl
  have hne : d ≠ 0 := by
    obtain ⟨u, hu, hneq⟩ := hdiff
    intro h0
    have h := hcoord ⟨u, lt_of_lt_of_le hu hk⟩
    rw [h0, coeff_zero, sub_eq_zero, hmsg u hu, hmsg' u hu] at h
    exact hneq h
  have hcard : hammingDist (fun u : Fin n => encodeUser g L n msg u)
        (fun u : Fin n => encodeUser g L n msg' u)
      = (Finset.univ.filter fun i : Fin n => d.coeff i ≠ 0).card := by
    refine Finset.card_equiv (Layout.equiv L hk) fun u => ?_
    simp only [Finset.mem_filter, Finset.mem_univ, true_and]
    rw [← hcoord u, sub_ne_zero]
  rw [hcard, ← card_support_eq_card_filter B hdeg]
  exact reportedBound_le_weight B hord hq hclosed (dvd_sub hgc hgc') hdeg hne

end BchDistanceBound
