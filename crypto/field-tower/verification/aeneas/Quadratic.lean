import QuadraticLoop
import TowerUnique

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open TowerSpec.Tower

universe u v w z

private theorem set_coefficient_spec {E : Type v} {F : Type z}
    (out : Slice E) (i : Usize) (e : E) (hi : i.val < out.length)
    (next : Slice E → Result F) {post : F → Prop}
    (hnext : next (out.set i e) ⦃ post ⦄) :
    (do
      let (old, setter) ← out.index_mut_usize i
      let result ← (setter old).update i e
      next result) ⦃ post ⦄ := by
  apply spec_bind (Slice.index_mut_usize_spec out i hi)
  rintro ⟨old, setter⟩ hpair
  change old = out.val[i.val]'hi ∧ setter = out.set i at hpair
  have unchanged : out.set i (out.val[i.val]'hi) = out := by
    apply (Slice.eq_iff _ _).mpr
    rw [Slice.set_val_eq, List.set_getElem_self]
  rw [hpair.1, hpair.2, Aeneas.Std.uncurry_apply_pair, unchanged]
  apply spec_bind (Slice.update_spec out i e hi)
  intro result hr
  simpa only [hr] using hnext

/-- Compute the three unreduced coefficients, writing the first two output slots. -/
private theorem quadratic_prefix_spec {B : Type u} {E : Type v} {R : Type w} {F : Type z}
    [Lean.Grind.CommRing R] (base : FieldTower.Base B E) (b : B)
    (x y out : Slice E) (repr : E → R)
    (hx : x.val.length = 2) (hy : y.val.length = 2) (hout : out.val.length = 2)
    (hmul : ∀ a b', base.mul b a b' ⦃ product => repr product = repr a * repr b' ⦄)
    (hadd : ∀ a b', base.add b a b' ⦃ sum => repr sum = repr a + repr b' ⦄)
    (next : Slice E → E → Result F) {post : F → Prop}
    (hnext : ∀ (init : Slice E) (high : E),
      init.val.map repr =
        [repr (x.val[0]'(by omega)) * repr (y.val[0]'(by omega)),
         repr (x.val[0]'(by omega)) * repr (y.val[1]'(by omega)) +
           repr (x.val[1]'(by omega)) * repr (y.val[0]'(by omega))] →
      repr high = repr (x.val[1]'(by omega)) * repr (y.val[1]'(by omega)) →
      next init high ⦃ post ⦄) :
    (do
      let xHigh ← x.index_usize 1#usize
      let yHigh ← y.index_usize 1#usize
      let high ← base.mul b xHigh yHigh
      let xLow ← x.index_usize 0#usize
      let yLow ← y.index_usize 0#usize
      let low ← base.mul b xLow yLow
      let (oldLow, setLow) ← out.index_mut_usize 0#usize
      let outLow ← (setLow oldLow).update 0#usize low
      let crossLeft ← base.mul b xLow yHigh
      let crossRight ← base.mul b xHigh yLow
      let cross ← base.add b crossLeft crossRight
      let (oldCross, setCross) ← outLow.index_mut_usize 1#usize
      let init ← (setCross oldCross).update 1#usize cross
      next init high) ⦃ post ⦄ := by
  apply spec_bind (Slice.index_usize_spec x (1#usize) (by simp [hx]))
  intro xHigh hxHigh
  apply spec_bind (Slice.index_usize_spec y (1#usize) (by simp [hy]))
  intro yHigh hyHigh
  apply spec_bind (hmul xHigh yHigh)
  intro high hhigh
  apply spec_bind (Slice.index_usize_spec x (0#usize) (by simp [hx]))
  intro xLow hxLow
  apply spec_bind (Slice.index_usize_spec y (0#usize) (by simp [hy]))
  intro yLow hyLow
  apply spec_bind (hmul xLow yLow)
  intro low hlow
  apply set_coefficient_spec out (0#usize) low (by simp [hout])
  apply spec_bind (hmul xLow yHigh)
  intro crossLeft hcrossLeft
  apply spec_bind (hmul xHigh yLow)
  intro crossRight hcrossRight
  apply spec_bind (hadd crossLeft crossRight)
  intro cross hcross
  have outLowBound : (1#usize).val < (out.set (0#usize) low).length := by
    simp [hout]
  apply set_coefficient_spec _ (1#usize) cross outLowBound
  apply hnext
  · have contents :
        ((out.set (0#usize) low).set (1#usize) cross).val = [low, cross] := by
      rw [Slice.set_val_eq, Slice.set_val_eq]
      change (out.val.set 0 low).set 1 cross = [low, cross]
      rw [List.eq_getElem_of_length_eq_two _ hout]
      rfl
    rw [contents]
    change xLow = x.val[0]'(by omega) at hxLow
    change xHigh = x.val[1]'(by omega) at hxHigh
    change yLow = y.val[0]'(by omega) at hyLow
    change yHigh = y.val[1]'(by omega) at hyHigh
    simp only [List.map_cons, List.map_nil, hlow, hcross, hcrossLeft, hcrossRight,
      hxLow, hxHigh, hyLow, hyHigh]
  · change xHigh = x.val[1]'(by omega) at hxHigh
    change yHigh = y.val[1]'(by omega) at hyHigh
    simpa only [hxHigh, hyHigh] using hhigh

private theorem vector_head_spec {E : Type v} (xs : alloc.vec.Vec E) (a : E)
    (h : xs.val.head? = some a) : xs.index_usize (0#usize) ⦃ x => x = a ⦄ := by
  obtain ⟨tail, heq⟩ := List.head?_eq_some_iff.mp h
  have hbound : (0#usize).val < xs.length := by simp [heq]
  apply spec_mono (alloc.vec.Vec.index_usize_spec xs (0#usize) hbound)
  intro x hx
  have get : xs.val[0]'(by simpa using hbound) = a := by simp [heq]
  exact hx.trans get

/-- The generated level-one quadratic branch computes the tower product and
leaves scratch intact. Only the first descriptor level is consulted. -/
theorem mul_into_quadratic_matches_tower {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] [DecidableEq R]
    (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (x y out scratch : Slice E) (repr : E → R)
    (terms : alloc.vec.Vec (Usize × alloc.vec.Vec E)) (r₀ r₁ : R)
    (hx : x.val.length = 2) (hy : y.val.length = 2) (hout : out.val.length = 2)
    (hlevel : self.levels.val.head? = some (2#usize, terms))
    (hterms : terms.val.map (fun p => (p.1.val, p.2.val.map repr)) =
      TowerSpec.sparse [[r₀], [r₁]])
    (hmul : ∀ a b, base.mul self.base a b ⦃ product => repr product = repr a * repr b ⦄)
    (hadd : ∀ a b, base.add self.base a b ⦃ sum => repr sum = repr a + repr b ⦄) :
    FieldTower.Tower.mul_into base base.corecloneCloneInst base.corecmpPartialEqInst self
      1#usize x y out scratch ⦃ result =>
        result.1.val.map repr =
          ((quadraticTower r₀ r₁).multiply (quadraticTower_valid r₀ r₁)
            (quadraticElement r₀ r₁ (repr (x.val[0]'(by omega))) (repr (x.val[1]'(by omega))))
            (quadraticElement r₀ r₁ (repr (y.val[0]'(by omega))) (repr (y.val[1]'(by omega))))).val ∧
        result.2 = scratch ⦄ := by
  have notZero : (1#usize) ≠ (0#usize) := by scalar_tac
  rw [FieldTower.Tower.mul_into.eq_1, ite_eq_right notZero]
  apply spec_bind (Usize.sub_spec (x := 1#usize) (y := 1#usize) (Nat.le_refl _))
  intro i hi
  have iZero : i = (0#usize) := UScalar.eq_of_val_eq (by simpa using hi.1)
  subst i
  rw [alloc.vec.Vec.index_slice_index]
  apply spec_bind (vector_head_spec self.levels (2#usize, terms) hlevel)
  intro level hl
  rw [hl, Aeneas.Std.uncurry_apply_pair]
  simp only
  apply quadratic_prefix_spec base self.base x y out repr hx hy hout hmul hadd
  intro init high hInitial hHigh
  apply spec_bind (mul_into_loop0_spec base self.base repr hadd hmul init terms high
    _ _ r₀ r₁ hInitial hterms)
  intro result hresult
  apply (spec_ok _).mpr
  refine ⟨?_, rfl⟩
  rw [← quadraticShortcut_val_eq_multiply, hresult, hHigh]
  rfl

#print axioms mul_into_quadratic_matches_tower

end FieldTowerVerification
