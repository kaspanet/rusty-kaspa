import MulConvolution
import Proofs
import DescriptorSpec

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)

universe u v w

variable {B : Type u} {E : Type v} {R : Type w}

/-- The extracted reduction term loop applies the sparse rule to the live
prefix below the high coefficient, preserving both of its physical slices. -/
theorem mul_reduce_terms_spec [Add R] (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R)
    (t k s : Usize) (product : List R → List R → List R) {P : E → Prop}
    (child : ProductAt ops base levels repr P (t.val - 1) s.val product)
    (terms : Vec (Usize × Vec E)) (m : Usize) (out pending leading rest : Slice E) (term : Usize)
    (ht : 0 < t.val) (hm : k.val ≤ m.val)
    (hterms : ∀ entry ∈ terms.val, entry.1.val < k.val ∧ entry.2.val.length = s.val)
    (hout : out.length = k.val * s.val) (hprefix : out.length + pending.length = m.val * s.val)
    (hword : out.length + pending.length ≤ Usize.max) (hleading : s.val ≤ leading.length)
    (hrest : s.val - 1 ≤ rest.length)
    (validTerms : ValidTerms P terms) (validOut : AllCoeffs P out.val)
    (validPending : AllCoeffs P pending.val) (validLeading : AllCoeffs P leading.val) :
    FieldTower.Tower.add_product_generic_loop2_loop0 ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t out terms k s rest m pending leading term ⦃ result =>
        result.1.length = out.length ∧ result.2.1.length = rest.length ∧ result.2.2.length = pending.length ∧
        AllCoeffs P (result.1.val ++ result.2.2.val) ∧
        (result.1.val ++ result.2.2.val).map repr = reduceTerms product s.val (m.val - k.val)
          ((leading.val.map repr).take s.val) ((representedTerms repr terms).drop term.val)
          ((out.val ++ pending.val).map repr) ⦄ := by
  by_cases inside : term.val < terms.val.length
  · have condition : term < terms.len := by simpa only [UScalar.lt_equiv, Vec.len_val] using inside
    rw [FieldTower.Tower.add_product_generic_loop2_loop0.eq_1, ite_eq_left condition]
    rw [alloc.vec.Vec.index_slice_index]
    apply spec_bind (alloc.vec.Vec.index_usize_spec terms term inside)
    rintro ⟨idx, c⟩ hentry
    change (idx, c) = terms.val[term.val]'inside at hentry
    obtain ⟨hidx, hcWidth⟩ := hterms (idx, c) (hentry ▸ List.getElem_mem inside)
    apply spec_bind (reduction_index_spec m k idx hidx hm)
    intro dest ⟨hdest, hdBound, _, _⟩
    have blockFits : (dest.val + 1) * s.val ≤ out.length + pending.length := by
      rw [hprefix]
      exact Nat.mul_le_mul_right _ (by omega)
    apply spec_bind (mul_coefficient_spec ops out pending k s dest hout blockFits hword)
    rintro ⟨target, back⟩ ⟨targetLen, targetVal, backSpec⟩
    have predBound : (1#usize).val ≤ t.val := by simpa using show 1 ≤ t.val by omega
    apply spec_bind (Usize.sub_spec predBound)
    intro lower hlower
    have lowerVal : lower.val = t.val - 1 := by simpa using hlower.1
    rw [Slice.index_SliceIndexRangeUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeUsizeSlice.index.step_spec
      ⟨0#usize, s⟩ leading (by scalar_tac) hleading)
    intro source ⟨sourceValues, sourceWidth⟩
    change source.val = leading.val.slice (0#usize).val s.val at sourceValues
    have sourceExact : source.length = s.val := by simpa using sourceWidth
    have sourceRepr : source.val.map repr = (leading.val.map repr).take s.val := by simp [sourceValues]
    have coefficientSize : (alloc.vec.Vec.deref c).length = s.val := by simpa [alloc.vec.Vec.deref] using hcWidth
    have coefficientValid : AllCoeffs P (alloc.vec.Vec.deref c).val := by
      simpa only [alloc.vec.Vec.deref, Slice.from_val] using
        validTerms (idx, c) (hentry ▸ List.getElem_mem inside)
    have sourceValid : AllCoeffs P source.val := by rw [sourceValues]; exact validLeading.slice _ _
    have targetValid : AllCoeffs P target.val := by rw [targetVal]; exact (validOut.append validPending).slice _ _
    apply spec_bind (child lower (alloc.vec.Vec.deref c) source target rest lowerVal
      coefficientSize sourceExact targetLen hrest coefficientValid sourceValid targetValid)
    rintro ⟨changed, rest1⟩ ⟨changedLen, rest1Len, changedValid, changedVal⟩
    change changed.length = s.val at changedLen
    change rest1.length = rest.length at rest1Len
    simp only [alloc.vec.Vec.deref, Slice.from_val] at changedVal
    have termsLimit : terms.val.length ≤ Usize.max := terms.property
    have inc : term.val + (1#usize).val ≤ Usize.max := by
      simpa using show term.val + 1 ≤ Usize.max by omega
    apply spec_bind (Usize.add_spec inc)
    intro next hnext
    have nextVal : next.val = term.val + 1 := by simpa using hnext
    obtain ⟨out1Len, pending1Len, update⟩ := backSpec changed changedLen
    generalize hback : back changed = buffers at out1Len pending1Len update ⊢
    obtain ⟨out1, pending1⟩ := buffers
    simp only [Aeneas.Std.uncurry_apply_pair]
    change out1.length = out.length at out1Len
    change pending1.length = pending.length at pending1Len
    have updateValues := coefficient_update_repr repr s.val dest.val _ _ target changed
      (product (c.val.map repr) (source.val.map repr)) targetVal changedVal update
    have updateValid : AllCoeffs P (out1.val ++ pending1.val) := by
      change out1.val ++ pending1.val = _ at update
      rw [update]
      exact (validOut.append validPending).setSlice _ changedValid
    apply spec_mono (mul_reduce_terms_spec ops base levels repr t k s product child terms m out1 pending1 leading rest1
      next ht hm hterms (by omega) (by omega) (by omega) hleading (by omega)
      validTerms updateValid.append_left updateValid.append_right validLeading)
    intro result ⟨outSize, restSize, pendingSize, canonical, values⟩
    refine ⟨outSize.trans out1Len, restSize.trans rest1Len, pendingSize.trans pending1Len, canonical, ?_⟩
    have dropHead : (representedTerms repr terms).drop term.val =
        (idx.val, c.val.map repr) :: (representedTerms repr terms).drop next.val := by
      unfold representedTerms
      rw [← List.map_drop, List.drop_eq_getElem_cons inside, ← hentry, List.map_cons, nextVal, List.map_drop]
    rw [dropHead, reduceTerms, values, updateValues, hdest, sourceRepr]
  · have condition : ¬ term < terms.len := by simpa only [UScalar.lt_equiv, Vec.len_val] using inside
    rw [FieldTower.Tower.add_product_generic_loop2_loop0.eq_1, ite_eq_right condition]
    refine (spec_ok _).mpr ⟨rfl, rfl, rfl, validOut.append validPending, ?_⟩
    have dropEmpty : (representedTerms repr terms).drop term.val = [] := by
      apply List.drop_of_length_le
      simpa [representedTerms] using Nat.le_of_not_gt inside
    rw [dropEmpty, reduceTerms]
termination_by terms.val.length - term.val
decreasing_by omega

/-- Reduce the high powers in descending order. Only the high slice is split
at the current leading coefficient. The low slice stays the output buffer. -/
theorem mul_reduce_blocks_spec [Add R] (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R)
    (t k s : Usize) (product : List R → List R → List R) {P : E → Prop}
    (child : ProductAt ops base levels repr P (t.val - 1) s.val product)
    (terms : Vec (Usize × Vec E)) (m : Usize) (out high rest : Slice E) (ht : 0 < t.val)
    (hout : out.length = k.val * s.val) (hlive : m.val * s.val ≤ out.length + high.length)
    (hword : out.length + high.length ≤ Usize.max)
    (hterms : ∀ entry ∈ terms.val, entry.1.val < k.val ∧ entry.2.val.length = s.val)
    (hrest : s.val - 1 ≤ rest.length)
    (validTerms : ValidTerms P terms) (validOut : AllCoeffs P out.val) (validHigh : AllCoeffs P high.val) :
    FieldTower.Tower.add_product_generic_loop2 ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t out terms k s high rest m ⦃ result =>
        result.1.length = out.length ∧ result.2.1.length = high.length ∧ result.2.2.length = rest.length ∧
        AllCoeffs P (result.1.val ++ result.2.1.val) ∧
        (result.1.val ++ result.2.1.val).map repr = reduceBlocks product k.val s.val (representedTerms repr terms)
          (m.val - k.val) ((out.val ++ high.val).map repr) ⦄ := by
  by_cases inside : k.val < m.val
  · have condition : m > k := inside
    rw [FieldTower.Tower.add_product_generic_loop2.eq_1, ite_eq_left condition]
    have predBound : (1#usize).val ≤ m.val := by simpa using show 1 ≤ m.val by omega
    apply spec_bind (Usize.sub_spec predBound)
    intro next hnext
    have nextVal : next.val = m.val - 1 := by simpa using hnext.1
    have nextK : k.val ≤ next.val := by omega
    apply spec_bind (Usize.sub_spec nextK)
    intro shift hshift
    have shifted : k.val + shift.val = next.val := by omega
    have liveBoundary : k.val * s.val + shift.val * s.val = next.val * s.val := by
      rw [← Nat.add_mul, shifted]
    have highNeeded : shift.val * s.val + s.val ≤ high.length := by
      have nextM : next.val + 1 = m.val := by omega
      rw [← nextM, Nat.add_mul, Nat.one_mul, ← liveBoundary] at hlive
      omega
    have highLimit : high.length ≤ Usize.max := high.length_ineq
    apply spec_bind (Usize.mul_spec (x := shift) (y := s) (by omega))
    intro cut hcut
    have cutFits : cut ≤ high.length := by omega
    apply spec_bind (core.slice.Slice.split_at_mut.spec high cut cutFits)
    rintro ⟨⟨pending, leading⟩, back⟩ ⟨pendingLen, leadingLen, pendingVal, leadingVal, backSpec⟩
    change pending.length = cut.val at pendingLen
    change leading.length = high.length - cut.val at leadingLen
    change pending.val = high.val.take cut.val at pendingVal
    change leading.val = high.val.drop cut.val at leadingVal
    have validPending : AllCoeffs P pending.val := by rw [pendingVal]; exact validHigh.take _
    have validLeading : AllCoeffs P leading.val := by rw [leadingVal]; exact validHigh.drop _
    have prefixWidth : out.length + pending.length = next.val * s.val := by omega
    apply spec_bind (mul_reduce_terms_spec ops base levels repr t k s product child terms next out pending leading rest
      0#usize ht nextK hterms hout prefixWidth (by omega) (by omega) hrest
      validTerms validOut validPending validLeading)
    rintro ⟨out1, rest1, pending1⟩ ⟨out1Len, rest1Len, pending1Len, reducedValid, reduced⟩
    change out1.length = out.length at out1Len
    change rest1.length = rest.length at rest1Len
    change pending1.length = pending.length at pending1Len
    obtain ⟨backValues, backSize⟩ := backSpec pending1 leading (pending1Len.trans pendingLen) leadingLen
    have backValid : AllCoeffs P (back (pending1, leading)).val := by
      rw [backValues]
      exact reducedValid.append_right.append validLeading
    apply spec_mono (mul_reduce_blocks_spec ops base levels repr t k s product child terms next out1 (back (pending1, leading))
      rest1 ht (by omega) (by omega) (by omega) hterms (by omega) validTerms reducedValid.append_left backValid)
    intro result ⟨outSize, highSize, restSize, canonical, values⟩
    refine ⟨outSize.trans out1Len, highSize.trans backSize, restSize.trans rest1Len, canonical, ?_⟩
    have remaining : m.val - k.val = next.val - k.val + 1 := by omega
    have exactBoundary : (k.val + (next.val - k.val)) * s.val = out.val.length + cut.val := by
      change (k.val + (next.val - k.val)) * s.val = out.length + cut.val
      rw [show k.val + (next.val - k.val) = next.val by omega]
      omega
    change (out1.val ++ pending1.val).map repr = _ at reduced
    have prefixValues : (out.val ++ pending.val).map repr =
        ((out.val ++ high.val).map repr).take (out.val.length + cut.val) := by
      rw [← List.map_take, List.take_length_add_append, pendingVal]
    have suffixValues : leading.val.map repr =
        ((out.val ++ high.val).map repr).drop (out.val.length + cut.val) := by
      rw [← List.map_drop, List.drop_length_add_append, leadingVal]
    rw [remaining, reduceBlocks, values, backValues, ← List.append_assoc, List.map_append,
      reduced, exactBoundary, ← prefixValues, ← suffixValues]
    simp only [show (0#usize).val = 0 by simp, List.drop_zero]
  · have condition : ¬ m > k := inside
    rw [FieldTower.Tower.add_product_generic_loop2.eq_1, ite_eq_right condition]
    refine (spec_ok _).mpr ⟨rfl, rfl, rfl, validOut.append validHigh, ?_⟩
    rw [show m.val - k.val = 0 by omega, reduceBlocks]
termination_by m.val - k.val
decreasing_by omega

end FieldTowerVerification
