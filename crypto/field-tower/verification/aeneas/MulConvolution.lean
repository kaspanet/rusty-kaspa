import MulBuffers
import MulBounds

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w z

variable {B : Type u} {E : Type v} {R : Type w}

theorem coefficientBlock_length (xs : List R) (s i : Nat) (fits : (i + 1) * s ≤ xs.length) :
    (coefficientBlock s i xs).length = s := by
  have endpoint : (i + 1) * s = i * s + s := by rw [Nat.add_mul, Nat.one_mul]
  simp only [coefficientBlock, List.slice_length, endpoint]
  omega

private theorem read_operand_block {F : Type z} (xs : Slice E) (k s index : Usize)
    (shape : xs.length = k.val * s.val) (hi : index.val < k.val)
    (next : Usize → Slice E → Result F) {post : F → Prop}
    (hnext : ∀ i block, i.val = index.val + 1 → block.length = s.val →
      block.val = coefficientBlock s.val index.val xs.val → next i block ⦃ post ⦄) :
    (do
      let start ← index * s
      let i ← index + 1#usize
      let stop ← i * s
      let block ← core.slice.index.Slice.index (core.slice.index.SliceIndexRangeUsizeSlice E)
        xs {start, «end» := stop}
      next i block) ⦃ post ⦄ := by
  obtain ⟨order, bound⟩ := multiplication_operand_block_bounds (s := s.val) hi
  have xsLimit : xs.length ≤ Usize.max := xs.length_ineq
  apply spec_bind (Usize.mul_spec (x := index) (y := s) (by omega))
  intro start hstart
  have kLimit : k.val ≤ Usize.max := by scalar_tac
  have inc : index.val + (1#usize).val ≤ Usize.max := by
    simpa using show index.val + 1 ≤ Usize.max by omega
  apply spec_bind (Usize.add_spec inc)
  intro i hnextVal
  have hnextNat : i.val = index.val + 1 := by simpa using hnextVal
  apply spec_bind (Usize.mul_spec (x := i) (y := s) (by rw [hnextNat]; omega))
  intro stop hstop
  have stopVal : stop.val = (index.val + 1) * s.val := by simpa [hnextNat] using hstop
  have startVal : start.val = index.val * s.val := hstart
  rw [Slice.index_SliceIndexRangeUsizeSliceInst]
  apply spec_bind (core.slice.index.SliceIndexRangeUsizeSlice.index.step_spec
    ⟨start, stop⟩ xs (by change start.val ≤ stop.val; omega) (by change stop.val ≤ xs.length; omega))
  intro block hblock
  obtain ⟨content, width⟩ := hblock
  have exactWidth : block.length = s.val := by
    change block.length = stop.val - start.val at width
    rw [width, stopVal, startVal, Nat.add_mul, Nat.one_mul]
    omega
  refine hnext i block hnextNat exactWidth ?_
  change block.val = xs.val.slice start.val stop.val at content
  simpa only [coefficientBlock, ← startVal, ← stopVal] using content

theorem coefficient_update_repr [Add R] (repr : E → R) (s i : Nat) (old new : List E)
    (target changed : Slice E) (product : List R)
    (targetValue : target.val = coefficientBlock s i old)
    (changedValue : changed.val.map repr = List.zipWith (· + ·) (target.val.map repr) product)
    (updated : new = old.setSlice! (i * s) changed.val) :
    new.map repr = addCoefficientBlock s i (old.map repr) product := by
  rw [updated, List.map_setSlice!, changedValue, targetValue, map_coefficientBlock, addCoefficientBlock]

/-- The extracted inner convolution accumulates one lower-level product at
each right-hand coefficient into the correct low or high block. -/
theorem mul_convolve_right_coeffs_spec [Add R] (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E))) (repr : E → R)
    (t k s : Usize) (product : List R → List R → List R) {P : E → Prop}
    (child : ProductAt ops base levels repr P (t.val - 1) s.val product)
    (x y out high rest : Slice E) (i j : Usize) (ht : 0 < t.val) (degreeFits : 2 * k.val ≤ Usize.max)
    (hi : i.val < k.val) (hx : x.length = k.val * s.val) (hy : y.length = k.val * s.val)
    (hout : out.length = k.val * s.val) (hpoly : out.length + high.length = (2 * k.val - 1) * s.val)
    (hword : out.length + high.length ≤ Usize.max) (hrest : s.val - 1 ≤ rest.length)
    (validX : AllCoeffs P x.val) (validY : AllCoeffs P y.val)
    (validOut : AllCoeffs P out.val) (validHigh : AllCoeffs P high.val) :
    FieldTower.Tower.add_product_generic_loop1_loop0 ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out k s high rest i j ⦃ result =>
        result.1.length = out.length ∧ result.2.1.length = high.length ∧ result.2.2.length = rest.length ∧
        AllCoeffs P (result.1.val ++ result.2.1.val) ∧
        (result.1.val ++ result.2.1.val).map repr = convolveRightCoeffs product s.val i.val (x.val.map repr) (y.val.map repr)
          (k.val - j.val) j.val ((out.val ++ high.val).map repr) ⦄ := by
  by_cases inside : j.val < k.val
  · have condition : j < k := inside
    rw [FieldTower.Tower.add_product_generic_loop1_loop0.eq_1, ite_eq_left condition]
    apply spec_bind (Usize.add_spec (x := i) (y := j) (by omega))
    intro dest hdest
    have blockFits : (dest.val + 1) * s.val ≤ out.length + high.length := by
      rw [hpoly]
      exact Nat.mul_le_mul_right _ (by omega)
    apply spec_bind (mul_coefficient_spec ops out high k s dest hout blockFits hword)
    rintro ⟨target, back⟩ ⟨targetLen, targetVal, backSpec⟩
    have predBound : (1#usize).val ≤ t.val := by simpa using show 1 ≤ t.val by omega
    apply spec_bind (Usize.sub_spec predBound)
    intro lower hlower
    have lowerVal : lower.val = t.val - 1 := by simpa using hlower.1
    apply read_operand_block x k s i hx hi
    intro _ a _ haLen ha
    apply read_operand_block y k s j hy inside
    intro next b hnext hbLen hb
    have aValid : AllCoeffs P a.val := by rw [ha]; exact validX.slice _ _
    have bValid : AllCoeffs P b.val := by rw [hb]; exact validY.slice _ _
    have targetValid : AllCoeffs P target.val := by rw [targetVal]; exact (validOut.append validHigh).slice _ _
    apply spec_bind (child lower a b target rest lowerVal haLen hbLen targetLen hrest aValid bValid targetValid)
    rintro ⟨changed, rest1⟩ ⟨changedLen, rest1Len, changedValid, changedVal⟩
    change changed.length = s.val at changedLen
    change rest1.length = rest.length at rest1Len
    obtain ⟨out1Len, high1Len, update⟩ := backSpec changed changedLen
    generalize hback : back changed = buffers at out1Len high1Len update ⊢
    obtain ⟨out1, high1⟩ := buffers
    simp only [hback, Aeneas.Std.uncurry_apply_pair]
    change out1.length = out.length at out1Len
    change high1.length = high.length at high1Len
    have updateValues := coefficient_update_repr repr s.val dest.val _ _ target changed
      (product (a.val.map repr) (b.val.map repr)) targetVal changedVal update
    have updateValid : AllCoeffs P (out1.val ++ high1.val) := by
      change out1.val ++ high1.val = _ at update
      rw [update]
      exact (validOut.append validHigh).setSlice _ changedValid
    apply spec_mono (mul_convolve_right_coeffs_spec ops base levels repr t k s product child x y out1 high1 rest1 i next
      ht degreeFits hi hx hy (by omega) (by omega) (by omega) (by omega)
      validX validY updateValid.append_left updateValid.append_right)
    intro result ⟨outSize, highSize, restSize, canonical, values⟩
    refine ⟨outSize.trans out1Len, highSize.trans high1Len, restSize.trans rest1Len, canonical, ?_⟩
    have remaining : k.val - j.val = k.val - next.val + 1 := by omega
    rw [remaining, convolveRightCoeffs, values, updateValues, hdest, ha, hb, map_coefficientBlock,
      map_coefficientBlock, hnext]
  · have condition : ¬ j < k := inside
    rw [FieldTower.Tower.add_product_generic_loop1_loop0.eq_1, ite_eq_right condition]
    refine (spec_ok _).mpr ⟨rfl, rfl, rfl, validOut.append validHigh, ?_⟩
    rw [show k.val - j.val = 0 by omega, convolveRightCoeffs]
termination_by k.val - j.val
decreasing_by omega

/-- The extracted outer convolution visits the left-hand coefficients in
increasing order and keeps the output, high coefficients and child scratch
at their original capacities. -/
theorem mul_convolve_left_coeffs_spec [Add R] (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E))) (repr : E → R)
    (t k s : Usize) (product : List R → List R → List R) {P : E → Prop}
    (child : ProductAt ops base levels repr P (t.val - 1) s.val product)
    (x y out high rest : Slice E) (i : Usize) (ht : 0 < t.val) (degreeFits : 2 * k.val ≤ Usize.max)
    (hx : x.length = k.val * s.val) (hy : y.length = k.val * s.val)
    (hout : out.length = k.val * s.val) (hpoly : out.length + high.length = (2 * k.val - 1) * s.val)
    (hword : out.length + high.length ≤ Usize.max) (hrest : s.val - 1 ≤ rest.length)
    (validX : AllCoeffs P x.val) (validY : AllCoeffs P y.val)
    (validOut : AllCoeffs P out.val) (validHigh : AllCoeffs P high.val) :
    FieldTower.Tower.add_product_generic_loop1 ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out k s high rest i ⦃ result =>
        result.1.length = out.length ∧ result.2.1.length = high.length ∧ result.2.2.length = rest.length ∧
        AllCoeffs P (result.1.val ++ result.2.1.val) ∧
        (result.1.val ++ result.2.1.val).map repr = convolveLeftCoeffs product k.val s.val (x.val.map repr) (y.val.map repr)
          (k.val - i.val) i.val ((out.val ++ high.val).map repr) ⦄ := by
  by_cases inside : i.val < k.val
  · have condition : i < k := inside
    rw [FieldTower.Tower.add_product_generic_loop1.eq_1, ite_eq_left condition]
    apply spec_bind (mul_convolve_right_coeffs_spec ops base levels repr t k s product child x y out high rest
      i 0#usize ht degreeFits inside hx hy hout hpoly hword hrest validX validY validOut validHigh)
    rintro ⟨out1, high1, rest1⟩ ⟨out1Len, high1Len, rest1Len, rightValid, rightValues⟩
    change out1.length = out.length at out1Len
    change high1.length = high.length at high1Len
    change rest1.length = rest.length at rest1Len
    have inc : i.val + (1#usize).val ≤ Usize.max := by
      simpa using show i.val + 1 ≤ Usize.max by omega
    apply spec_bind (Usize.add_spec inc)
    intro next hnext
    have nextVal : next.val = i.val + 1 := by simpa using hnext
    apply spec_mono (mul_convolve_left_coeffs_spec ops base levels repr t k s product child x y out1 high1 rest1 next
      ht degreeFits hx hy (by omega) (by omega) (by omega) (by omega)
      validX validY rightValid.append_left rightValid.append_right)
    intro result ⟨outSize, highSize, restSize, canonical, values⟩
    refine ⟨outSize.trans out1Len, highSize.trans high1Len, restSize.trans rest1Len, canonical, ?_⟩
    have remaining : k.val - i.val = k.val - next.val + 1 := by omega
    rw [remaining, convolveLeftCoeffs, values, nextVal]
    simp only [rightValues, show (0#usize).val = 0 by simp, Nat.sub_zero]
  · have condition : ¬ i < k := inside
    rw [FieldTower.Tower.add_product_generic_loop1.eq_1, ite_eq_right condition]
    refine (spec_ok _).mpr ⟨rfl, rfl, rfl, validOut.append validHigh, ?_⟩
    rw [show k.val - i.val = 0 by omega, convolveLeftCoeffs]
termination_by k.val - i.val
decreasing_by omega

end FieldTowerVerification
