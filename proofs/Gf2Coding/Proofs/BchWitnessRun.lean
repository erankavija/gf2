/-
  Gf2Coding.Proofs.BchWitnessRun — obligation O-6 (issue 501cf341), L6.8 and L6.9: the
  extracted `witness_longest_run` (`crates/gf2-coding/src/bch/spec.rs`) returns the model's
  witnessed run, and the bound it reports is at most the weight of every nonzero codeword.
  Production path, extraction scope and assumptions-register row A-14: section O-6 of
  `.jit/docs/501cf341-bch-bound-vandermonde-proof/proof-sketch.md`.

  Binding mode: extraction. Every theorem here is about the Charon/Aeneas translation in
  `Gf2Coding.Funs`, whose definitions record their source lines: `witness_longest_run`, its fill
  loop `witness_longest_run_loop0`, its scan `witness_longest_run_loop1` and its run loop
  `witness_longest_run_loop1_loop0`, with the structure `bch.spec.BchDistanceBound` and the
  exponent type `bch.spec.RootExponent` of `Gf2Coding.Types`. The public accessor
  `BchDistanceBound::minimum_distance_lower_bound` is not extracted, because Charon's
  `--start-from` does not resolve inherent-impl items; it returns the stored field that L6.9
  bounds. What stays refinement-bound is the call in `assemble`: that the slice is the image of
  the model's defining set (row A-01) and that it meets L6.8's preconditions (row A-14).

  Aeneas models `+` as failing on overflow, where release builds wrap. L6.8 proves the
  translation returns `ok` under `2 * n ≤ Usize.max`, so no addition overflows there and the
  two semantics agree.

  Axiom footprint: this module declares no axiom and contains no `sorry`.
-/
import Aeneas
import Gf2Core.Proofs.ResultSpec
import Gf2Core.Proofs.BchGenerator
import Gf2Core.Proofs.BchDistanceBound
import Gf2Coding.Funs

open Aeneas Aeneas.Std Result ControlFlow Error Aeneas.Std.WP
open gf2_coding BchGenerator

set_option maxHeartbeats 1600000
set_option linter.unusedSectionVars false

noncomputable section

attribute [local instance 0] Classical.propDecidable

namespace BchWitnessRun

variable {n : ℕ} [NeZero n]

/-- The presence vector the fill loop leaves: entry `i` records `i ∈ T`. -/
def PresentSpec (T : Finset (ZMod n)) (present : alloc.vec.Vec Bool) : Prop :=
  present.val.length = n ∧ ∀ i < n, present.val[i]? = some (decide (((i : ℕ) : ZMod n) ∈ T))

/-- An in-bounds read of a presence vector is membership. -/
theorem present_get {T : Finset (ZMod n)} {present : alloc.vec.Vec Bool}
    (hP : PresentSpec T present) {i : ℕ} (hi : i < present.val.length) :
    present.val[i] = decide (((i : ℕ) : ZMod n) ∈ T) := by
  have h := hP.2 i (hP.1 ▸ hi)
  rw [List.getElem?_eq_getElem hi] at h
  exact Option.some_inj.1 h

/-- The modular index `(a + b) % n` names the exponent `a + b`. -/
theorem natCast_add_mod (a b : ℕ) : (((a + b) % n : ℕ) : ZMod n) = (a : ZMod n) + (b : ZMod n) := by
  rw [ZMod.natCast_mod, Nat.cast_add]

/-- A run that stops at the cycle length or at an absent exponent is `runLen`. -/
theorem runLen_eq_of {T : Finset (ZMod n)} {s : ZMod n} {r : ℕ} (hle : r ≤ n)
    (hmem : ∀ i < r, s + (i : ZMod n) ∈ T) (hstop : r = n ∨ s + (r : ZMod n) ∉ T) :
    runLen T s = r := by
  unfold runLen
  rw [Nat.find_eq_iff]
  refine ⟨hstop, fun m hm => ?_⟩
  rintro (h | h)
  · omega
  · exact h (hmem m hm)

/-- The run loop (`crates/gf2-coding/src/bch/spec.rs` lines 1364–1366) counts `runLen` from
`start`. -/
theorem run_loop_spec (T : Finset (ZMod n)) (length : Usize) (hn : length.val = n)
    (hfit : 2 * n ≤ Usize.max) (present : alloc.vec.Vec Bool) (hP : PresentSpec T present)
    (start : Usize) (hs : start.val < n) :
    bch.spec.witness_longest_run_loop1_loop0 length present start 0#usize
      ⦃ r => r.val = runLen T ((start.val : ℕ) : ZMod n) ⦄ := by
  unfold bch.spec.witness_longest_run_loop1_loop0
  apply loop.spec_decr_nat (measure := fun run : Usize => n - run.val)
    (inv := fun run : Usize => run.val ≤ n ∧
      ∀ i < run.val, ((start.val : ℕ) : ZMod n) + (i : ZMod n) ∈ T)
  · rintro run ⟨hle, hmem⟩
    simp only [bch.spec.witness_longest_run_loop1_loop0.body]
    split
    · step as ⟨i, hi⟩
      step as ⟨i1, hi1⟩
      step as ⟨b, hb⟩
      have hidx : ((i1.val : ℕ) : ZMod n) = ((start.val : ℕ) : ZMod n) + ((run.val : ℕ) : ZMod n) := by
        rw [hi1, hi, hn, natCast_add_mod]
      rw [present_get hP (by rw [hP.1, hi1, hn]; exact Nat.mod_lt _ (Nat.pos_of_neZero n)),
        hidx] at hb
      split
      next hbt =>
        step as ⟨run1, hrun1⟩
        refine ⟨by scalar_tac, fun j hj => ?_, by scalar_tac⟩
        rcases Nat.lt_succ_iff_lt_or_eq.1 (hrun1 ▸ hj) with hj | rfl
        · exact hmem j hj
        · rw [hbt] at hb
          exact of_decide_eq_true hb.symm
      next hbf =>
        simp only [spec_ok]
        refine (runLen_eq_of hle hmem (Or.inr fun h => hbf ?_)).symm
        rw [hb]
        exact decide_eq_true h
    · simp only [spec_ok]
      exact (runLen_eq_of hle hmem (Or.inl (by scalar_tac))).symm
  · exact ⟨by simp, by simp⟩

/-- The outer scan's invariant after the starts below `k`: `br` bounds every run opened below
`k`, and either no run has been recorded (`br = 0`, `bs = 0`) or `bs` is the least start below
`k` whose run has length `br`. -/
def ScanInv (T : Finset (ZMod n)) (k bs br : ℕ) : Prop :=
  (∀ m < k, IsRunStart T ((m : ℕ) : ZMod n) → runLen T ((m : ℕ) : ZMod n) ≤ br) ∧
  ((br = 0 ∧ bs = 0) ∨
    (bs < k ∧ IsRunStart T ((bs : ℕ) : ZMod n) ∧ runLen T ((bs : ℕ) : ZMod n) = br ∧
      ∀ m < bs, IsRunStart T ((m : ℕ) : ZMod n) → runLen T ((m : ℕ) : ZMod n) < br))

/-- The scan starts with no recorded run. -/
theorem scanInv_zero (T : Finset (ZMod n)) : ScanInv T 0 0 0 :=
  ⟨fun _ h => absurd h (Nat.not_lt_zero _), Or.inl ⟨rfl, rfl⟩⟩

/-- A start that opens no run longer than the recorded one keeps the record. -/
theorem scanInv_keep {T : Finset (ZMod n)} {k bs br : ℕ} (h : ScanInv T k bs br)
    (hk : IsRunStart T ((k : ℕ) : ZMod n) → runLen T ((k : ℕ) : ZMod n) ≤ br) :
    ScanInv T (k + 1) bs br := by
  refine ⟨fun m hm hrs => ?_, ?_⟩
  · rcases Nat.lt_succ_iff_lt_or_eq.1 hm with hm | rfl
    · exact h.1 m hm hrs
    · exact hk hrs
  · rcases h.2 with h2 | ⟨hlt, h2⟩
    · exact Or.inl h2
    · exact Or.inr ⟨by omega, h2⟩

/-- A run start whose run is strictly longer replaces the record, which is the strict
`run > best_run` comparison that keeps the least start among equal runs. -/
theorem scanInv_take {T : Finset (ZMod n)} {k bs br : ℕ} (h : ScanInv T k bs br)
    (hk : IsRunStart T ((k : ℕ) : ZMod n)) (hlt : br < runLen T ((k : ℕ) : ZMod n)) :
    ScanInv T (k + 1) k (runLen T ((k : ℕ) : ZMod n)) := by
  refine ⟨fun m hm hrs => ?_, Or.inr ⟨by omega, hk, rfl, fun m hm hrs => ?_⟩⟩
  · rcases Nat.lt_succ_iff_lt_or_eq.1 hm with hm | rfl
    · exact (h.1 m hm hrs).trans hlt.le
    · exact le_rfl
  · exact lt_of_le_of_lt (h.1 m hm hrs) hlt

/-- The predecessor index `(k + n - 1) % n` names the exponent `k - 1`. -/
theorem natCast_add_sub_one_mod (k : ℕ) :
    (((k + n - 1) % n : ℕ) : ZMod n) = ((k : ℕ) : ZMod n) - 1 := by
  have hn : 1 ≤ k + n := by have := Nat.pos_of_neZero n; omega
  rw [ZMod.natCast_mod, Nat.cast_sub hn, Nat.cast_add, ZMod.natCast_self]
  simp

/-- The scan loop (`crates/gf2-coding/src/bch/spec.rs` lines 1359–1371) maintains `ScanInv`
over the starts it has passed. -/
theorem scan_loop_spec (T : Finset (ZMod n)) (length : Usize) (hn : length.val = n)
    (hfit : 2 * n ≤ Usize.max) (present : alloc.vec.Vec Bool) (hP : PresentSpec T present)
    (iter : core.ops.range.Range Usize) (hstart : iter.start.val ≤ n) (hend : iter.end = length)
    (bs br : Usize) (hinv : ScanInv T iter.start.val bs.val br.val) :
    bch.spec.witness_longest_run_loop1 iter length present bs br
      ⦃ r => ScanInv T n r.1.val r.2.val ⦄ := by
  unfold bch.spec.witness_longest_run_loop1
  apply loop.spec_decr_nat
    (measure := fun x : core.ops.range.Range Usize × Usize × Usize => n - x.1.start.val)
    (inv := fun x : core.ops.range.Range Usize × Usize × Usize =>
      x.1.start.val ≤ n ∧ x.1.end = length ∧ ScanInv T x.1.start.val x.2.1.val x.2.2.val)
  · rintro ⟨it, bs1, br1⟩ ⟨hle, hit, hI⟩
    dsimp only at hle hit hI
    simp only [bch.spec.witness_longest_run_loop1.body]
    by_cases hk : it.start.val < n
    · apply spec_bind (core.iter.range.IteratorRange.next_Usize_some_spec it
        (by rw [hit, hn]; exact hk))
      rintro ⟨o, it1⟩ ⟨ho, hst, hend1⟩
      subst ho
      have hidx : it.start.val < present.val.length := by rw [hP.1]; exact hk
      step as ⟨b, hb⟩
      rw [present_get hP hidx] at hb
      have hnext : it1.start.val ≤ n ∧ it1.end = length := ⟨by omega, hend1.trans hit⟩
      have hmeas : n - it1.start.val < n - it.start.val := by omega
      split
      next hbt =>
        rw [hbt] at hb
        have hmem : ((it.start.val : ℕ) : ZMod n) ∈ T := of_decide_eq_true hb.symm
        step as ⟨i, hi⟩
        step as ⟨i1, hi1⟩
        step as ⟨i2, hi2⟩
        have hidx2 : i2.val < present.val.length := by
          rw [hP.1, hi2, hn]; exact Nat.mod_lt _ (Nat.pos_of_neZero n)
        step as ⟨b1, hb1⟩
        rw [present_get hP hidx2] at hb1
        have hcast : ((i2.val : ℕ) : ZMod n) = ((it.start.val : ℕ) : ZMod n) - 1 := by
          rw [hi2, hi1, hi, hn, ← natCast_add_sub_one_mod]
        rw [hcast] at hb1
        split
        next hb1t =>
          rw [hb1t] at hb1
          have hprev : ((it.start.val : ℕ) : ZMod n) - 1 ∈ T := of_decide_eq_true hb1.symm
          simp only [spec_ok]
          refine ⟨hnext.1, hnext.2, ?_, hmeas⟩
          rw [hst]
          exact scanInv_keep hI fun hrs => absurd hprev hrs.2
        next hb1f =>
          have hprev : ((it.start.val : ℕ) : ZMod n) - 1 ∉ T := fun h =>
            hb1f (by rw [hb1]; exact decide_eq_true h)
          have hrs : IsRunStart T ((it.start.val : ℕ) : ZMod n) := ⟨hmem, hprev⟩
          step with run_loop_spec T length hn hfit present hP it.start hk as ⟨run, hrun⟩
          split
          next hgt =>
            simp only [spec_ok]
            refine ⟨hnext.1, hnext.2, ?_, hmeas⟩
            rw [hst, hrun]
            exact scanInv_take hI hrs (by rw [← hrun]; scalar_tac)
          next hngt =>
            simp only [spec_ok]
            refine ⟨hnext.1, hnext.2, ?_, hmeas⟩
            rw [hst]
            exact scanInv_keep hI fun _ => by rw [← hrun]; scalar_tac
      next hbf =>
        have hnot : ((it.start.val : ℕ) : ZMod n) ∉ T := fun h =>
          hbf (by rw [hb]; exact decide_eq_true h)
        simp only [spec_ok]
        refine ⟨hnext.1, hnext.2, ?_, hmeas⟩
        rw [hst]
        exact scanInv_keep hI fun hrs => absurd hrs.1 hnot
    · apply spec_bind (core.iter.range.IteratorRange.next_Usize_none_spec it
        (by rw [hit, hn]; omega))
      rintro ⟨o, it1⟩ ⟨ho, -⟩
      subst ho
      have : it.start.val = n := by omega
      refine (spec_ok _).2 ?_
      show ScanInv T n bs1.val br1.val
      rwa [this] at hI
  · exact ⟨hstart, hend, hinv⟩

/-- One more element of a prefix. -/
theorem exists_mem_take_succ {α : Type*} {l : List α} {k : ℕ} (hk : k < l.length)
    (P : α → Prop) :
    (∃ e ∈ l.take (k + 1), P e) ↔ (∃ e ∈ l.take k, P e) ∨ P l[k] := by
  rw [List.take_add_one, List.getElem?_eq_getElem hk]
  simp only [Option.toList_some, List.mem_append, List.mem_singleton]
  constructor
  · rintro ⟨e, he | rfl, hp⟩
    exacts [Or.inl ⟨e, he, hp⟩, Or.inr hp]
  · rintro (⟨e, he, hp⟩ | hp)
    exacts [⟨e, Or.inl he, hp⟩, ⟨_, Or.inr rfl, hp⟩]

/-- The fill loop (`crates/gf2-coding/src/bch/spec.rs` lines 1353–1355) marks exactly the
exponents of the slice. -/
theorem fill_loop_spec (ds : Slice bch.spec.RootExponent) (hlt : ∀ e ∈ ds.val, e.val < n)
    (hfit : n ≤ Usize.max) (k : ℕ) (hk : k ≤ ds.val.length) (present : alloc.vec.Vec Bool)
    (hlen : present.val.length = n)
    (hinv : ∀ i < n, present.val[i]? = some (decide (∃ e ∈ ds.val.take k, e.val = i))) :
    bch.spec.witness_longest_run_loop0 ⟨ds, k⟩ present
      ⦃ p => p.val.length = n ∧
        ∀ i < n, p.val[i]? = some (decide (∃ e ∈ ds.val, e.val = i)) ⦄ := by
  unfold bch.spec.witness_longest_run_loop0
  apply loop.spec_decr_nat
    (measure := fun x : core.slice.iter.Iter bch.spec.RootExponent × alloc.vec.Vec Bool =>
      ds.val.length - x.1.i)
    (inv := fun x : core.slice.iter.Iter bch.spec.RootExponent × alloc.vec.Vec Bool =>
      x.1.slice = ds ∧ x.1.i ≤ ds.val.length ∧ x.2.val.length = n ∧
        ∀ i < n, x.2.val[i]? = some (decide (∃ e ∈ ds.val.take x.1.i, e.val = i)))
  · rintro ⟨it, p⟩ ⟨hsl, hi, hl, hp⟩
    dsimp only at hsl hi hl hp
    subst hsl
    simp only [bch.spec.witness_longest_run_loop0.body, core.slice.iter.IteratorSliceIter.next]
    by_cases hlt' : it.i < it.slice.val.length
    · have hc : it.i < (it.slice.len : ℕ) := by simpa using hlt'
      simp only [hc, ↓reduceDIte, bind_ok, bch.spec.RootExponent.get, lift]
      have hev : it.slice[it.i].val < n := hlt _ (List.getElem_mem _)
      have hcast : (UScalar.cast UScalarTy.Usize it.slice[it.i]).val = it.slice[it.i].val := by
        rw [UScalar.cast_val_eq]
        apply Nat.mod_eq_of_lt
        have : Usize.max < 2 ^ UScalarTy.Usize.numBits := by
          simp only [Usize.max, Usize.numBits, UScalarTy.numBits]
          exact Nat.sub_lt (Nat.two_pow_pos _) Nat.one_pos
        omega
      step as ⟨x, back, hx, hback⟩
      subst hback
      have hval : (p.set (UScalar.cast UScalarTy.Usize it.slice[it.i]) true).val
          = p.val.set it.slice[it.i].val true := by
        rw [alloc.vec.Vec.set_val_eq, hcast]
      refine ⟨by omega, by simp [hval, hl], fun i hin => ?_, by omega⟩
      rw [hval, List.getElem?_set]
      split_ifs with heq hlen'
      · simp only [Option.some.injEq]
        exact (decide_eq_true ((exists_mem_take_succ hlt'
          (fun e : bch.spec.RootExponent => e.val = i)).2 (Or.inr heq))).symm
      · omega
      · rw [hp i hin]
        simp only [Option.some.injEq, decide_eq_decide]
        rw [exists_mem_take_succ hlt' (fun e : bch.spec.RootExponent => e.val = i)]
        exact ⟨Or.inl, fun h => h.resolve_right heq⟩
    · have hc : ¬ it.i < (it.slice.len : ℕ) := by simpa using hlt'
      simp only [hc, ↓reduceDIte, bind_ok]
      refine (spec_ok _).2 ?_
      have hend : it.i = it.slice.val.length := by omega
      show p.val.length = n ∧ ∀ i < n, p.val[i]? = some (decide (∃ e ∈ it.slice.val, e.val = i))
      refine ⟨hl, fun i hin => ?_⟩
      rw [hp i hin, hend, List.take_length]
  · exact ⟨rfl, hk, hlen, hinv⟩

/-- After the whole cycle, the record is the model's `bestRun` and `bestStart`, given a defining
set that reaches the scan. -/
theorem scanInv_final {T : Finset (ZMod n)} {bs br : ℕ} (h : ScanInv T n bs br) (h0 : T ≠ ∅)
    (hu : T ≠ Finset.univ) :
    br = bestRun T ∧ bs = bestStart T (runStarts_nonempty T h0 hu) ∧ bs < n := by
  have hbound : ∀ t ∈ runStarts T, runLen T t ≤ br := fun t ht => by
    have := h.1 t.val (ZMod.val_lt t) (by rw [ZMod.natCast_zmod_val]; exact (mem_runStarts T).1 ht)
    rwa [ZMod.natCast_zmod_val] at this
  obtain ⟨s, hsm⟩ := runStarts_nonempty T h0 hu
  have hpos : 1 ≤ runLen T s := by
    have h1 := le_runLen_of_forall T (s := s) (m := 1) fun i hi => by
      have hi0 : i = 0 := by omega
      subst hi0
      simpa using ((mem_runStarts T).1 hsm).1
    have := Nat.pos_of_neZero n
    rw [min_eq_left (by omega)] at h1
    exact h1
  have hs := hbound s hsm
  rcases h.2 with ⟨hbr, -⟩ | ⟨hbs, hbsrs, hbsrun, hmin⟩
  · omega
  have hbr : br = bestRun T := le_antisymm
    (by rw [← hbsrun]; exact Finset.le_sup (f := runLen T) ((mem_runStarts T).2 hbsrs))
    (Finset.sup_le hbound)
  refine ⟨hbr, ?_, hbs⟩
  unfold bestStart
  rw [eq_comm, Nat.find_eq_iff]
  refine ⟨⟨hbsrs, hbsrun.trans hbr⟩, fun m hm ⟨hrsm, hrunm⟩ => ?_⟩
  have := hmin m hm hrsm
  omega

/-- The defining set a slice of exponents names: its entries read as residues modulo `n`. This
is `T_ds` of section §2a of `.jit/docs/501cf341-bch-bound-vandermonde-proof/proof-sketch.md`. -/
def definingSet (n : ℕ) (ds : Slice bch.spec.RootExponent) : Finset (ZMod n) :=
  (ds.val.map fun e => ((e.val : ℕ) : ZMod n)).toFinset

/-- Membership of an exponent below `n` is presence in the slice. -/
theorem mem_definingSet_iff {ds : Slice bch.spec.RootExponent} (hlt : ∀ e ∈ ds.val, e.val < n)
    {i : ℕ} (hi : i < n) :
    ((i : ℕ) : ZMod n) ∈ definingSet n ds ↔ ∃ e ∈ ds.val, e.val = i := by
  simp only [definingSet, List.mem_toFinset, List.mem_map]
  refine exists_congr fun e => and_congr_right fun he => ?_
  rw [ZMod.natCast_eq_natCast_iff', Nat.mod_eq_of_lt (hlt e he), Nat.mod_eq_of_lt hi]

/-- Distinct entries below `n` name distinct exponents. -/
theorem card_definingSet {ds : Slice bch.spec.RootExponent} (hlt : ∀ e ∈ ds.val, e.val < n)
    (hnodup : (ds.val.map fun e : bch.spec.RootExponent => e.val).Nodup) :
    (definingSet n ds).card = ds.val.length := by
  have hmap : (ds.val.map fun e : bch.spec.RootExponent => ((e.val : ℕ) : ZMod n))
      = (ds.val.map fun e : bch.spec.RootExponent => e.val).map (fun v : ℕ => (v : ZMod n)) := by
    rw [List.map_map]; rfl
  have hnd : (ds.val.map fun e : bch.spec.RootExponent => ((e.val : ℕ) : ZMod n)).Nodup := by
    rw [hmap]
    refine hnodup.map_on fun a ha b hb hab => ?_
    obtain ⟨ea, hea, rfl⟩ := List.mem_map.1 ha
    obtain ⟨eb, heb, rfl⟩ := List.mem_map.1 hb
    rw [ZMod.natCast_eq_natCast_iff', Nat.mod_eq_of_lt (hlt ea hea),
      Nat.mod_eq_of_lt (hlt eb heb)] at hab
    exact hab
  rw [definingSet, List.toFinset_card_of_nodup hnd, List.length_map]

/-- **L6.8 (extraction refinement).** Under the preconditions production's caller guarantees
(register row A-14), the extracted `witness_longest_run` terminates without failure and returns
exactly the model's witness on the defining set its slice names.

Extracted definitions bound: `gf2_coding.bch.spec.witness_longest_run` with its loops
`witness_longest_run_loop0` (the fill loop, `crates/gf2-coding/src/bch/spec.rs` lines
1353–1355), `witness_longest_run_loop1` (the scan, lines 1359–1371) and
`witness_longest_run_loop1_loop0` (the run, lines 1364–1366), the structure
`bch.spec.BchDistanceBound` and the exponent type `bch.spec.RootExponent`, all in
`Gf2Coding.Funs` and `Gf2Coding.Types`. -/
theorem witness_longest_run_spec (ds : Slice bch.spec.RootExponent) (len : Usize)
    (hpos : 0 < len.val) (hfit : 2 * len.val ≤ Usize.max)
    (hlt : ∀ e ∈ ds.val, e.val < len.val)
    (hnodup : (ds.val.map fun e : bch.spec.RootExponent => e.val).Nodup) :
    haveI : NeZero len.val := ⟨hpos.ne'⟩
    bch.spec.witness_longest_run ds len ⦃ r =>
      r.consecutive_root_count.val = witnessedRun (definingSet len.val ds) ∧
      r.minimum_distance_lower_bound.val = reportedBound (definingSet len.val ds) ∧
      r.first_root.map (fun e : bch.spec.RootExponent => e.val)
        = witnessedStart (definingSet len.val ds) ⦄ := by
  have : NeZero len.val := ⟨hpos.ne'⟩
  unfold bch.spec.witness_longest_run
  simp only [core.slice.Slice.is_empty, bind_ok]
  by_cases hemp : ds.val = []
  · have h0 : definingSet len.val ds = ∅ := by simp [definingSet, hemp]
    have hl : ds.length = 0 := by simp [Slice.length, hemp]
    simp only [hl, decide_true, ↓reduceIte, spec_ok]
    refine ⟨?_, ?_, ?_⟩
    · rw [witnessedRun_empty _ h0]; rfl
    · rw [reportedBound, witnessedRun_empty _ h0]; rfl
    · rw [witnessedStart_empty _ h0]; rfl
  have hne : definingSet len.val ds ≠ ∅ := by
    obtain ⟨e, he⟩ := List.exists_mem_of_ne_nil _ hemp
    exact Finset.ne_empty_of_mem (List.mem_toFinset.2 (List.mem_map_of_mem he))
  have hl : ¬ ds.length = 0 := by simpa [Slice.length] using hemp
  have hcard := card_definingSet hlt hnodup
  simp only [hl, decide_false, Bool.false_eq_true, ↓reduceIte]
  by_cases hfull : ds.val.length = len.val
  · have hu : definingSet len.val ds = Finset.univ :=
      Finset.eq_univ_of_card _ (by rw [hcard, hfull, ZMod.card])
    have heq : ds.len = len := by scalar_tac
    simp only [heq, ↓reduceIte]
    step as ⟨i1, hi1⟩
    refine ⟨?_, ?_, ?_⟩
    · rw [witnessedRun_univ _ hu]
    · rw [reportedBound, witnessedRun_univ _ hu, hi1]
    · rw [witnessedStart_univ _ hu]; rfl
  have hu : definingSet len.val ds ≠ Finset.univ := fun h => by
    have := congrArg Finset.card h
    rw [hcard, Finset.card_univ, ZMod.card] at this
    exact hfull this
  have hneq : ¬ ds.len = len := by scalar_tac
  simp only [hneq, ↓reduceIte]
  step with alloc.vec.from_elem_spec as ⟨present, hpv, hplen⟩
  simp only [SharedSlice.Insts.CoreIterTraitsCollectIntoIteratorSharedIter.into_iter, bind_ok]
  step with fill_loop_spec ds hlt (by omega) 0 (Nat.zero_le _) present (by simp [hpv])
    (fun i hi => by simp [hpv, hi]) as ⟨p1, hp1len, hp1⟩
  have hP : PresentSpec (definingSet len.val ds) p1 := ⟨hp1len, fun i hi => by
    rw [hp1 i hi]
    simp only [Option.some.injEq, decide_eq_decide]
    exact (mem_definingSet_iff hlt hi).symm⟩
  step with scan_loop_spec (definingSet len.val ds) len rfl hfit p1 hP { start := 0#usize, «end» := len } (by scalar_tac) rfl
    0#usize 0#usize (by simpa using scanInv_zero (definingSet len.val ds)) as ⟨bs, br, hI⟩
  obtain ⟨hbr, hbs, hbslt⟩ := scanInv_final hI hne hu
  have hbrle : br.val ≤ len.val := by
    rw [hbr]; exact Finset.sup_le fun t _ => runLen_le _ t
  have hcast : (UScalar.cast UScalarTy.U64 bs).val = bs.val := by
    rw [UScalar.cast_val_eq]
    apply Nat.mod_eq_of_lt
    have : Usize.max < 2 ^ 64 := by
      simp only [Usize.max, Usize.numBits]
      rcases System.Platform.numBits_eq with h | h <;> simp [h]
    rw [show UScalarTy.U64.numBits = 64 from rfl]
    omega
  simp only [lift, bind_ok]
  step as ⟨i2, hi2⟩
  refine ⟨?_, ?_, ?_⟩
  · rw [witnessedRun_eq_bestRun _ hne hu, hbr]
  · rw [reportedBound, witnessedRun_eq_bestRun _ hne hu, hi2, hbr]
  · rw [witnessedStart_eq_bestStart _ hne hu, ← hbs]
    simp [hcast]

/-- **L6.9 (the public claim on the extracted witness).** The bound the extracted
`witness_longest_run` returns is at most the weight of every nonzero codeword of the code whose
defining set its slice names: L6.8 composed with `BchDistanceBound.reportedBound_le_weight`
(L6.5). The positivity of the length is the `NeZero` instance the model's generator needs.

Refinement anchor for the step from `assemble` to this call: register rows A-01 and A-14;
`the_witnessed_bound_admits_no_lighter_nonzero_codeword` (`crates/gf2-coding/src/bch/spec.rs`)
decides the same inequality on the production generator and stored bound. -/
theorem minimum_distance_lower_bound_le_weight {B E : Type*} [Field B] [Field E] [Algebra B E]
    [Finite E] {α : E} (ds : Slice bch.spec.RootExponent) (len : Usize) [NeZero len.val]
    (hfit : 2 * len.val ≤ Usize.max) (hlt : ∀ e ∈ ds.val, e.val < len.val)
    (hnodup : (ds.val.map fun e : bch.spec.RootExponent => e.val).Nodup)
    (hord : orderOf α = len.val) (hq : Nat.Coprime (Nat.card B) len.val)
    (hclosed : ∀ j ∈ definingSet len.val ds,
      CyclotomicClosure.mu (Nat.card B) j ∈ definingSet len.val ds)
    {r : bch.spec.BchDistanceBound} (hr : bch.spec.witness_longest_run ds len = ok r)
    {c : Polynomial B} (hc : generator B hq α (definingSet len.val ds) ∣ c)
    (hdeg : c.degree < len.val) (hne : c ≠ 0) :
    r.minimum_distance_lower_bound.val ≤ c.support.card := by
  have h := witness_longest_run_spec ds len (Nat.pos_of_neZero _) hfit hlt hnodup
  rw [hr, spec_ok] at h
  rw [h.2.1]
  exact _root_.BchDistanceBound.reportedBound_le_weight B hord hq hclosed hc hdeg hne

end BchWitnessRun
