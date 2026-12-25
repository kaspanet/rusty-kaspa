import MulLoopSpec
import CoefficientValidity
import MulBounds

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w z

variable {B : Type u} {E : Type v} {R : Type w}

private theorem update_slot {F : Type z} (s : Slice E) (i : Usize) (x : E) (hi : i.val < s.length)
    (next : Slice E → Result F) {post : F → Prop}
    (hnext : next (s.set i x) ⦃ post ⦄) :
    (do
      let (old, back) ← s.index_mut_usize i
      let updated ← (back old).update i x
      next updated) ⦃ post ⦄ := by
  apply spec_bind (Slice.index_mut_usize_spec s i hi)
  rintro ⟨old, back⟩ hpair
  change old = s.val[i.val]'hi ∧ back = s.set i at hpair
  have unchanged : s.set i (s.val[i.val]'hi) = s := by
    apply (Slice.eq_iff _ _).mpr
    rw [Slice.set_val_eq, List.set_getElem_self]
  rw [hpair.1, hpair.2, Aeneas.Std.uncurry_apply_pair, unchanged]
  apply spec_bind (Slice.update_spec s i x hi)
  intro updated hup
  simpa only [hup] using hnext

/-- Replace the represented slots in `[start, stop)` using `replacement`.
Ranges of length zero preserve the entire input. -/
private def window (xs : List R) (start stop : Nat) (replacement : Nat → Option R) : List R → Prop :=
  fun result => result.length = xs.length ∧
    ∀ index, result[index]? =
      if start ≤ index ∧ index < stop then replacement index else xs[index]?

private theorem window_done (xs : List R) (start stop : Nat) (replacement : Nat → Option R)
    (h : stop ≤ start) : window xs start stop replacement xs := by
  refine ⟨rfl, fun index => ?_⟩
  have impossible : ¬(start ≤ index ∧ index < stop) := by omega
  rw [ite_eq_right impossible]

private theorem window_step {xs result : List R} {start stop : Nat} {value : R}
    {replacement replacement' : Nat → Option R}
    (hb : start < stop) (hx : start < xs.length)
    (hval : replacement start = some value)
    (hsame : ∀ index, start < index → replacement' index = replacement index)
    (h : window (xs.set start value) (start + 1) stop replacement' result) :
    window xs start stop replacement result := by
  refine ⟨by simpa using h.1, fun index => ?_⟩
  rw [h.2 index]
  by_cases same : index = start
  · subst index
    rw [ite_eq_right (by omega), ite_eq_left (by omega), List.getElem?_set_self hx, hval]
  · rw [List.getElem?_set_ne (Ne.symm same)]
    by_cases inside : start + 1 ≤ index ∧ index < stop
    · rw [ite_eq_left inside, ite_eq_left (by omega), hsame index (by omega)]
    · rw [ite_eq_right inside, ite_eq_right (by omega)]

private theorem zero_loop {R : Type w} [Zero R] (base : FieldTower.Base B E) (b : B)
    (repr : E → R) {P : E → Prop} (hzero : base.zero b ⦃ z => P z ∧ repr z = 0 ⦄)
    (r : Slice E) (i : Usize) (validPrefix : AllCoeffs P (r.val.take i.val)) :
    FieldTower.Tower.add_product_generic_loop0 base b r i ⦃ result =>
      AllCoeffs P result.val ∧
        window (r.val.map repr) i.val r.length (fun _ => some 0) (result.val.map repr) ⦄ := by
  by_cases inside : i.val < r.length
  · have condition : i < r.len := by simpa only [UScalar.lt_equiv, Slice.len_val] using inside
    rw [FieldTower.Tower.add_product_generic_loop0.eq_1, ite_eq_left condition]
    apply spec_bind hzero
    intro zero ⟨validZero, hzeroVal⟩
    apply update_slot r i zero inside
    have increment : i.val + (1#usize).val ≤ Usize.max := by
      have limit : r.length ≤ Usize.max := r.length_ineq
      simpa using show i.val + 1 ≤ Usize.max by omega
    apply spec_bind (Usize.add_spec increment)
    intro next hnext
    have advanced : next.val = i.val + 1 := by simpa using hnext
    have updatedPrefix : AllCoeffs P ((r.set i zero).val.take next.val) := by
      rw [Slice.set_val_eq, advanced, List.take_succ_eq_append_getElem (by simpa using inside),
        List.take_set_of_le (Nat.le_refl _), List.getElem_set_self]
      exact validPrefix.append (.cons validZero .nil)
    apply spec_mono (zero_loop base b repr hzero (r.set i zero) next updatedPrefix)
    intro result ⟨canonical, hresult⟩
    refine ⟨canonical, window_step (value := repr zero) (replacement' := fun _ => some 0)
      inside (by simpa using inside) ?_ (fun _ _ => rfl) ?_⟩
    · simp [hzeroVal]
    · simpa only [Slice.set_val_eq, List.map_set, Slice.set_length, hzeroVal, advanced] using hresult
  · have condition : ¬ i < r.len := by simpa only [UScalar.lt_equiv, Slice.len_val] using inside
    rw [FieldTower.Tower.add_product_generic_loop0.eq_1, ite_eq_right condition]
    have all := List.take_of_length_le (l := r.val) (Nat.le_of_not_gt inside)
    exact (spec_ok _).mpr ⟨all ▸ validPrefix, window_done _ _ _ _ (by omega)⟩
termination_by r.length - i.val
decreasing_by
  simp only [Slice.set_length]
  omega

/-- The generated initialization loop replaces every polynomial scratch slot
with a represented zero and preserves the slice length. -/
theorem mul_scratch_zero_spec [Zero R] (base : FieldTower.Base B E) (b : B)
    (repr : E → R) {P : E → Prop} (hzero : base.zero b ⦃ z => P z ∧ repr z = 0 ⦄) (r : Slice E) :
    FieldTower.Tower.add_product_generic_loop0 base b r 0#usize ⦃ result =>
      AllCoeffs P result.val ∧ result.val.map repr = List.replicate r.length 0 ⦄ := by
  apply spec_mono (zero_loop base b repr hzero r 0#usize (by simp [AllCoeffs]))
  intro result ⟨validResult, hout⟩
  refine ⟨validResult, List.ext_getElem? fun index => ?_⟩
  rw [hout.2 index, List.getElem?_replicate]
  by_cases inside : index < r.length
  · simp [inside]
  · simp [inside]

private theorem set_slice_fitted (xs values : List E) (offset : Nat)
    (fits : offset + values.length ≤ xs.length) :
    xs.setSlice! offset values = xs.take offset ++ values ++ xs.drop (offset + values.length) := by
  have takeAll : values.length ≤ xs.length - offset := by omega
  simp [List.setSlice!, Nat.min_eq_left takeAll]

private theorem set_low (low high values : List E) (offset : Nat)
    (fits : offset + values.length ≤ low.length) :
    low.setSlice! offset values ++ high = (low ++ high).setSlice! offset values := by
  have totalFits : offset + values.length ≤ (low ++ high).length := by simp; omega
  rw [set_slice_fitted _ _ _ fits, set_slice_fitted _ _ _ totalFits,
    List.take_append_of_le_length (by omega), List.drop_append_of_le_length fits, List.append_assoc]

private theorem set_high (low high values : List E) (offset : Nat)
    (fits : offset + values.length ≤ high.length) :
    low ++ high.setSlice! offset values = (low ++ high).setSlice! (low.length + offset) values := by
  have totalFits : low.length + offset + values.length ≤ (low ++ high).length := by simp; omega
  rw [set_slice_fitted _ _ _ fits, set_slice_fitted _ _ _ totalFits,
    List.take_length_add_append, Nat.add_assoc low.length, List.drop_length_add_append]
  simp only [List.append_assoc]

theorem coefficientBlock_take_drop (xs : List R) (width i : Nat) :
    coefficientBlock width i xs = (xs.drop (i * width)).take width := by
  simp [coefficientBlock, List.slice, Nat.add_mul]

theorem map_coefficientBlock (width index : Nat) (xs : List E) (repr : E → R) :
    (coefficientBlock width index xs).map repr = coefficientBlock width index (xs.map repr) := by
  simp [coefficientBlock_take_drop]

/-- The generated borrow selects one complete coefficient of the logical
polynomial `low ++ high`. Replacing it preserves both physical slice lengths. -/
theorem mul_coefficient_spec (ops : FieldTower.Base B E)
    (low high : Slice E) (k s i : Usize) (lowWidth : low.length = k.val * s.val)
    (fits : (i.val + 1) * s.val ≤ low.length + high.length)
    (total : low.length + high.length ≤ Usize.max) :
    FieldTower.Tower.coefficient ops ops.corecloneCloneInst ops.corecmpPartialEqInst low high s i
      ⦃ (target : Slice E) (back : Slice E → Slice E × Slice E) =>
        target.length = s.val ∧ target.val = coefficientBlock s.val i.val (low.val ++ high.val) ∧
        ∀ changed, changed.length = s.val →
          (back changed).1.length = low.length ∧ (back changed).2.length = high.length ∧
          (back changed).1.val ++ (back changed).2.val = (low.val ++ high.val).setSlice! (i.val * s.val) changed.val ⦄ := by
  unfold FieldTower.Tower.coefficient
  rw [Nat.add_mul, Nat.one_mul] at fits
  apply spec_bind (Usize.mul_spec (x := i) (y := s) (by omega))
  intro offset hoffset
  by_cases inLow : offset.val < low.length
  · have branch : offset < low.len := by simpa only [UScalar.lt_equiv, Slice.len_val] using inLow
    rw [ite_eq_left branch]
    have powLt : i.val < k.val := by
      by_contra h
      have impossible := Nat.mul_le_mul_right s.val (Nat.le_of_not_gt h)
      omega
    have lowFits : offset.val + s.val ≤ low.length := by
      have upto := Nat.mul_le_mul_right s.val (show i.val + 1 ≤ k.val by omega)
      rw [Nat.add_mul, Nat.one_mul] at upto
      omega
    apply spec_bind (Usize.add_spec (x := offset) (y := s) (by omega))
    intro stop hstop
    rw [Slice.index_mut_SliceIndexRangeUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeUsizeSlice.index_mut.step_spec ⟨offset, stop⟩ low
      (by change offset.val ≤ stop.val; omega) (by change stop.val ≤ low.length; omega))
    rintro ⟨target, back⟩ ⟨targetVal, targetLen, backSpec⟩
    have lowFitsList : offset.val + s.val ≤ low.val.length := lowFits
    apply (spec_ok _).mpr
    refine ⟨?_, ?_, ?_⟩
    · simpa [hstop] using targetLen
    · change target.val = low.val.slice offset.val stop.val at targetVal
      rw [targetVal, coefficientBlock_take_drop, ← hoffset, hstop, List.slice,
        Nat.add_sub_cancel_left, List.drop_append_of_le_length (by omega)]
      rw [List.take_append_of_le_length (by simp only [List.length_drop]; omega)]
    · intro changed changedLen
      change changed.val.length = s.val at changedLen
      simp only [backSpec, Slice.setSlice!_length, Slice.setSlice!_val, true_and]
      rw [← hoffset]
      exact set_low low.val high.val changed.val offset.val (by omega)
  · have branch : ¬ offset < low.len := by simpa only [UScalar.lt_equiv, Slice.len_val] using inLow
    rw [ite_eq_right branch]
    apply spec_bind (Usize.sub_spec (x := offset) (y := low.len) (by simpa only [Slice.len_val] using Nat.le_of_not_gt inLow))
    intro relative hrelative
    have rel : relative.val = offset.val - low.length := by simpa only [Slice.len_val] using hrelative.1
    have highFits : relative.val + s.val ≤ high.length := by omega
    apply spec_bind (Usize.add_spec (x := relative) (y := s) (by omega))
    intro stop hstop
    rw [Slice.index_mut_SliceIndexRangeUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeUsizeSlice.index_mut.step_spec ⟨relative, stop⟩ high
      (by change relative.val ≤ stop.val; omega) (by change stop.val ≤ high.length; omega))
    rintro ⟨target, back⟩ ⟨targetVal, targetLen, backSpec⟩
    have offsetGe : low.val.length ≤ offset.val := Nat.le_of_not_gt inLow
    have highFitsList : relative.val + s.val ≤ high.val.length := highFits
    change relative.val = offset.val - low.val.length at rel
    have absolute : offset.val = low.val.length + relative.val := by omega
    apply (spec_ok _).mpr
    refine ⟨?_, ?_, ?_⟩
    · simpa [hstop] using targetLen
    · change target.val = high.val.slice relative.val stop.val at targetVal
      rw [targetVal, coefficientBlock_take_drop, ← hoffset, absolute, List.drop_length_add_append,
        List.slice, hstop, Nat.add_sub_cancel_left]
    · intro changed changedLen
      change changed.val.length = s.val at changedLen
      simp only [backSpec, Slice.setSlice!_length, Slice.setSlice!_val, true_and]
      rw [← hoffset, absolute]
      exact set_high low.val high.val changed.val relative.val (by omega)

end FieldTowerVerification
