import FieldTower
import TowerLaws
import TowerProduct
import CoefficientValidity

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

/-- Both checked operations succeed and the result is the bounded destination
from the low-first reduction law. The bound in 64 bits also holds on 32-bit hosts. -/
theorem reduction_index_spec (m k i : Usize) (hi : i.val < k.val) (hk : k.val ≤ m.val) :
    FieldTower.reduction_index m k i ⦃ result =>
      result.val = m.val - k.val + i.val ∧ result.val < m.val ∧ result.val < 2 ^ 64 ∧
        m.val - k.val < 2 ^ 64 ⦄ := by
  have hm : m.val < 2 ^ System.Platform.numBits := UScalar.hBounds m
  have hm64 : m.val < 2 ^ 64 :=
    Nat.lt_of_lt_of_le hm (Nat.pow_le_pow_right (by decide) System.Platform.numBits_le)
  have ⟨smaller, indexBound, subtractionBound⟩ :=
    TowerLaws.reductionIndexBounds m.val k.val i.val hi hk hm64
  unfold FieldTower.reduction_index
  apply spec_bind (Usize.sub_spec hk)
  intro offset hoffset
  have hadd : offset.val + i.val ≤ Usize.max := by
    rw [hoffset.1, Usize.max, Usize.numBits, UScalarTy.Usize_numBits_eq]
    omega
  apply spec_mono (Usize.add_spec hadd)
  intro result hresult
  have exactIndex : result.val = m.val - k.val + i.val := hresult.trans (by rw [hoffset.1])
  exact ⟨exactIndex, exactIndex ▸ smaller, exactIndex ▸ indexBound, subtractionBound⟩

universe u v w

/-- The generated default implementation obeys the fused accumulation law
when the supplied multiplication and addition obey their coefficient laws. -/
theorem add_mul_default_spec {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R]
    (baseInst : FieldTower.Base B E) (base : B) (repr : E → R) (sum a b : E)
    (hmul : ∀ x y, baseInst.mul base x y ⦃ product => repr product = repr x * repr y ⦄)
    (hadd : ∀ x y, baseInst.add base x y ⦃ result => repr result = repr x + repr y ⦄) :
    FieldTower.Base.add_mul.default baseInst base sum a b
      ⦃ result => repr result = repr sum + repr a * repr b ⦄ := by
  unfold FieldTower.Base.add_mul.default
  apply spec_bind (hmul a b)
  intro product hproduct
  simpa only [hproduct] using hadd sum product

/-- At level zero, the generated kernel accumulates into the first
output coefficient and preserves the remaining output coefficients and scratch. -/
theorem add_product_base_canonical_spec {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R]
    (baseInst : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E)))
    (x y out scratch : Slice E) (repr : E → R)
    (hx : 0 < x.val.length) (hy : 0 < y.val.length) (hout : 0 < out.val.length)
    {P : E → Prop}
    (haddMul : ∀ sum a b, P sum → P a → P b → baseInst.add_mul base sum a b
      ⦃ result => P result ∧ repr result = repr sum + repr a * repr b ⦄)
    (validX : AllCoeffs P x.val) (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product baseInst baseInst.corecloneCloneInst baseInst.corecmpPartialEqInst
      base levels 0#usize x y out scratch ⦃ result =>
        ∃ coefficient, result.1.val = coefficient :: out.val.drop 1 ∧ result.2 = scratch ∧
          AllCoeffs P result.1.val ∧
          repr coefficient = repr (out.val[0]'hout) + repr (x.val[0]'hx) * repr (y.val[0]'hy) ⦄ := by
  rw [FieldTower.Tower.add_product.eq_1, ite_eq_left rfl]
  have outBound : (0#usize).val < out.length := by simpa using hout
  apply spec_bind (Slice.index_mut_usize_spec out (0#usize) outBound)
  rintro ⟨old, setter⟩ hpair
  change old = out.val[(0#usize).val]'outBound ∧ setter = out.set (0#usize) at hpair
  apply spec_bind (Slice.index_usize_spec x (0#usize) (by simpa using hx))
  intro a ha
  apply spec_bind (Slice.index_usize_spec y (0#usize) (by simpa using hy))
  intro b hb
  apply spec_bind (haddMul old a b (validOut _ (List.mem_of_getElem hpair.1.symm))
    (validX _ (List.mem_of_getElem ha.symm)) (validY _ (List.mem_of_getElem hb.symm)))
  intro coefficient ⟨canonical, hcoefficient⟩
  apply (spec_ok _).mpr
  refine ⟨coefficient, ?_, rfl, ?_, ?_⟩
  · rw [hpair.2, Slice.set_val_eq]
    change out.val.set 0 coefficient = coefficient :: out.val.drop 1
    cases hlist : out.val with
    | nil => simp [hlist] at hout
    | cons head tail => simp
  · rw [hpair.2, Slice.set_val_eq]
    exact validOut.set _ canonical
  · have oldValue : old = out.val[0]'hout := hpair.1
    change a = x.val[0]'hx at ha
    change b = y.val[0]'hy at hb
    simpa only [oldValue, ha, hb] using hcoefficient

theorem add_product_base_spec {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R]
    (baseInst : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E)))
    (x y out scratch : Slice E) (repr : E → R)
    (hx : 0 < x.val.length) (hy : 0 < y.val.length) (hout : 0 < out.val.length)
    (haddMul : ∀ sum a b, baseInst.add_mul base sum a b
      ⦃ result => repr result = repr sum + repr a * repr b ⦄) :
    FieldTower.Tower.add_product baseInst baseInst.corecloneCloneInst baseInst.corecmpPartialEqInst
      base levels 0#usize x y out scratch ⦃ result =>
        ∃ coefficient, result.1.val = coefficient :: out.val.drop 1 ∧ result.2 = scratch ∧
          repr coefficient = repr (out.val[0]'hout) + repr (x.val[0]'hx) * repr (y.val[0]'hy) ⦄ := by
  apply spec_mono (add_product_base_canonical_spec (P := fun _ => True) baseInst base levels x y out scratch repr
    hx hy hout (fun sum a b _ _ _ => spec_mono (haddMul sum a b) (fun _ h => ⟨True.intro, h⟩))
    (by simp [AllCoeffs]) (by simp [AllCoeffs]) (by simp [AllCoeffs]))
  rintro result ⟨coefficient, values, same, _, product⟩
  exact ⟨coefficient, values, same, product⟩

/-- On exact-width base slices, the represented output is the sum of the
original accumulator and the coefficient vector of the mathematical product. -/
theorem add_product_base_canonical_matches_tower {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] (baseInst : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E)))
    (x y out scratch : Slice E) (repr : E → R)
    (hx : x.val.length = 1) (hy : y.val.length = 1) (hout : out.val.length = 1)
    {P : E → Prop}
    (haddMul : ∀ sum a b, P sum → P a → P b → baseInst.add_mul base sum a b
      ⦃ result => P result ∧ repr result = repr sum + repr a * repr b ⦄)
    (validX : AllCoeffs P x.val) (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product baseInst baseInst.corecloneCloneInst baseInst.corecmpPartialEqInst
      base levels 0#usize x y out scratch ⦃ result =>
        result.1.val.map repr = ((TowerSpec.Tower.base : TowerSpec.Tower R).addElement
          ⟨out.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hout⟩
          ((TowerSpec.Tower.base : TowerSpec.Tower R).multiply True.intro
            ⟨x.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hx⟩
            ⟨y.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hy⟩)).val ∧
          result.2 = scratch ∧ AllCoeffs P result.1.val ⦄ := by
  apply spec_mono (add_product_base_canonical_spec baseInst base levels x y out scratch repr
    (by omega) (by omega) (by omega) haddMul validX validY validOut)
  rintro result ⟨coefficient, output, scratchSame, canonical, coefficientVal⟩
  refine ⟨?_, scratchSame, canonical⟩
  rw [output]
  change (coefficient :: out.val.drop 1).map repr =
    List.zipWith (· + ·) (out.val.map repr) [(x.val.map repr).headD 0 * (y.val.map repr).headD 0]
  obtain ⟨a, xs⟩ := List.length_eq_one_iff.mp hx
  obtain ⟨b, ys⟩ := List.length_eq_one_iff.mp hy
  obtain ⟨old, outs⟩ := List.length_eq_one_iff.mp hout
  simpa [xs, ys, outs] using congrArg (fun value => [value]) coefficientVal

theorem add_product_base_matches_tower {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] (baseInst : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E)))
    (x y out scratch : Slice E) (repr : E → R)
    (hx : x.val.length = 1) (hy : y.val.length = 1) (hout : out.val.length = 1)
    (haddMul : ∀ sum a b, baseInst.add_mul base sum a b
      ⦃ result => repr result = repr sum + repr a * repr b ⦄) :
    FieldTower.Tower.add_product baseInst baseInst.corecloneCloneInst baseInst.corecmpPartialEqInst
      base levels 0#usize x y out scratch ⦃ result =>
        result.1.val.map repr = ((TowerSpec.Tower.base : TowerSpec.Tower R).addElement
          ⟨out.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hout⟩
          ((TowerSpec.Tower.base : TowerSpec.Tower R).multiply True.intro
            ⟨x.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hx⟩
            ⟨y.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hy⟩)).val ∧
          result.2 = scratch ⦄ := by
  apply spec_mono (add_product_base_canonical_matches_tower (P := fun _ => True)
    baseInst base levels x y out scratch repr hx hy hout
    (fun sum a b _ _ _ => spec_mono (haddMul sum a b) (fun _ h => ⟨True.intro, h⟩))
    (by simp [AllCoeffs]) (by simp [AllCoeffs]) (by simp [AllCoeffs]))
  rintro result ⟨values, same, _⟩
  exact ⟨values, same⟩

#print axioms reduction_index_spec
#print axioms add_mul_default_spec
#print axioms add_product_base_spec
#print axioms add_product_base_matches_tower

end FieldTowerVerification
