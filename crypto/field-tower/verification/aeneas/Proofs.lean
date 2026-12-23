import FieldTower
import TowerLaws
import TowerProduct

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

/-- At level zero, the generated kernel reads the first two coefficients through
the checked slice model, sets the first output coefficient, and preserves the
remaining output coefficients and scratch. The sole backend law is its
successful multiplication as viewed through the coefficient representation. -/
theorem mul_into_base_spec {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (x y out scratch : Slice E) (repr : E → R)
    (hx : 0 < x.val.length) (hy : 0 < y.val.length) (hout : 0 < out.val.length)
    (hmul : ∀ a b, base.mul self.base a b ⦃ product => repr product = repr a * repr b ⦄) :
    FieldTower.Tower.mul_into base base.corecloneCloneInst base.corecmpPartialEqInst self
      0#usize x y out scratch ⦃ result =>
        ∃ product, result.1.val = product :: out.val.drop 1 ∧ result.2 = scratch ∧
          repr product = repr (x.val[0]'hx) * repr (y.val[0]'hy) ⦄ := by
  rw [FieldTower.Tower.mul_into.eq_1, ite_eq_left rfl]
  apply spec_bind (Slice.index_usize_spec x (0#usize) (by simpa using hx))
  intro a ha
  apply spec_bind (Slice.index_usize_spec y (0#usize) (by simpa using hy))
  intro b hb
  apply spec_bind (hmul a b)
  intro product hproduct
  have outBound : (0#usize).val < out.length := by simpa using hout
  apply spec_bind (Slice.index_mut_usize_spec out (0#usize) outBound)
  rintro ⟨old, setter⟩ hpair
  change old = out.val[(0#usize).val]'outBound ∧ setter = out.set (0#usize) at hpair
  rw [hpair.1, hpair.2]
  have unchanged : out.set (0#usize) (out.val[(0#usize).val]'outBound) = out := by
    apply (Slice.eq_iff _ _).mpr
    rw [Slice.set_val_eq, List.set_getElem_self]
  rw [Aeneas.Std.uncurry_apply_pair, unchanged]
  apply spec_bind (Slice.update_spec out (0#usize) product outBound)
  intro newOut hnewOut
  apply (spec_ok _).mpr
  refine ⟨product, ?_, rfl, ?_⟩
  · rw [hnewOut, Slice.set_val_eq]
    change out.val.set 0 product = product :: out.val.drop 1
    cases hlist : out.val with
    | nil => simp [hlist] at hout
    | cons head tail => simp
  · change a = x.val[0]'hx at ha
    change b = y.val[0]'hy at hb
    simpa only [ha, hb] using hproduct

/-- On exact-width level-zero slices, the whole output is the coefficient
vector computed by the tower's mathematical multiplication. -/
theorem mul_into_base_matches_tower {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (x y out scratch : Slice E) (repr : E → R)
    (hx : x.val.length = 1) (hy : y.val.length = 1) (hout : out.val.length = 1)
    (hmul : ∀ a b, base.mul self.base a b ⦃ product => repr product = repr a * repr b ⦄) :
    FieldTower.Tower.mul_into base base.corecloneCloneInst base.corecmpPartialEqInst self
      0#usize x y out scratch ⦃ result =>
        result.1.val.map repr = ((TowerSpec.Tower.base : TowerSpec.Tower R).multiply True.intro
          ⟨x.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hx⟩
          ⟨y.val.map repr, by simpa only [List.length_map, TowerSpec.Tower.width] using hy⟩).val ∧
          result.2 = scratch ⦄ := by
  apply spec_mono (mul_into_base_spec base self x y out scratch repr
    (by omega) (by omega) (by omega) hmul)
  rintro result ⟨product, output, scratchSame, productVal⟩
  refine ⟨?_, scratchSame⟩
  rw [output]
  change (product :: out.val.drop 1).map repr =
    [(x.val.map repr).headD 0 * (y.val.map repr).headD 0]
  obtain ⟨a, xs⟩ := List.length_eq_one_iff.mp hx
  obtain ⟨b, ys⟩ := List.length_eq_one_iff.mp hy
  obtain ⟨_, outs⟩ := List.length_eq_one_iff.mp hout
  simpa [xs, ys, outs] using congrArg (fun coefficient => [coefficient]) productVal

#print axioms reduction_index_spec
#print axioms mul_into_base_spec
#print axioms mul_into_base_matches_tower

end FieldTowerVerification
