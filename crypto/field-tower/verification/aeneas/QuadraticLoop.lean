import FieldTower
import TowerSparse

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)

universe u v w

variable {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R]

private theorem vec_index {A : Type v} (v : Vec A) (i : Usize) (hi : i.val < v.val.length) :
    alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice A) v i
      ⦃ x => x = v.val[i.val] ⦄ := by
  exact Slice.index_usize_spec v.slice i hi

private theorem represented_at (repr : E → R) (xs : List E) (i : Nat) (hi : i < xs.length)
    (x : E) (hx : x = xs[i]) : repr x = ((xs.map repr)[i]?).getD 0 := by
  rw [hx, List.getElem?_map, List.getElem?_eq_getElem hi]
  rfl

private theorem loop0_done (baseInst : FieldTower.Base B E) (base : B)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (term : Usize)
    (reached : terms.val.length ≤ term.val) (post : Slice E → Prop) (satisfied : post out) :
    FieldTower.Tower.mul_into_loop0 baseInst base out terms high term ⦃ result => post result ⦄ := by
  have finished : ¬ term < terms.len := by
    change ¬ term.val < terms.len.val
    rw [alloc.vec.Vec.len_val]
    exact Nat.not_lt_of_ge reached
  rw [FieldTower.Tower.mul_into_loop0.eq_1, ite_eq_right finished]
  exact (spec_ok _).mpr satisfied

private theorem loop0_step (baseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    (hadd : ∀ a b, baseInst.add base a b ⦃ sum => repr sum = repr a + repr b ⦄)
    (hmul : ∀ a b, baseInst.mul base a b ⦃ product => repr product = repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (term next index : Usize)
    (coefficients : Vec E) (c : R)
    (entry : terms.val[term.val]? = some (index, coefficients))
    (hcoeff : coefficients.val.map repr = [c])
    (outBound : index.val < out.val.length) (advanced : next.val = term.val + 1)
    (post : Slice E → Prop)
    (proceed : ∀ updated : Slice E, updated.val.map repr =
      (out.val.map repr).set index.val (((out.val.map repr)[index.val]?).getD 0 + c * repr high) →
        FieldTower.Tower.mul_into_loop0 baseInst base updated terms high next
          ⦃ result => post result ⦄) :
    FieldTower.Tower.mul_into_loop0 baseInst base out terms high term ⦃ result => post result ⦄ := by
  obtain ⟨termBound, hentry⟩ := List.getElem?_eq_some_iff.mp entry
  have loopBound : term < terms.len := by
    change term.val < terms.len.val
    rw [alloc.vec.Vec.len_val]
    exact termBound
  have coeffWidth : coefficients.val.length = 1 := by
    simpa using congrArg List.length hcoeff
  have coeffBound : (0#usize).val < coefficients.val.length := by simp [coeffWidth]
  rw [FieldTower.Tower.mul_into_loop0.eq_1, ite_eq_left loopBound]
  apply spec_bind (vec_index terms term termBound)
  intro row hrow
  rw [hrow, hentry]
  apply spec_bind (vec_index coefficients (0#usize) coeffBound)
  intro coefficient hcoefficient
  have coeffValue : repr coefficient = c := by
    have hh := represented_at repr coefficients.val (0#usize).val coeffBound coefficient hcoefficient
    simpa [hcoeff] using hh
  apply spec_bind (hmul coefficient high)
  intro reduced hreduced
  apply spec_bind (Slice.index_usize_spec out index outBound)
  intro old hold
  apply spec_bind (hadd old reduced)
  intro sum hsum
  apply spec_bind (Slice.index_mut_usize_spec out index outBound)
  rintro ⟨before, setter⟩ hpair
  change before = out.val[index.val]'outBound ∧ setter = out.set index at hpair
  rw [hpair.1, hpair.2]
  have unchanged : out.set index (out.val[index.val]'outBound) = out := by
    apply (Slice.eq_iff _ _).mpr
    rw [Slice.set_val_eq, List.set_getElem_self]
  rw [Aeneas.Std.uncurry_apply_pair, unchanged]
  apply spec_bind (Slice.update_spec out index sum outBound)
  intro updated hupdated
  have addBound : term.val + (1#usize).val ≤ Usize.max := by
    have nextBound : next.val ≤ Usize.max := by scalar_tac
    simpa [advanced] using nextBound
  apply spec_bind (Usize.add_spec addBound)
  intro counter hcounter
  have same : counter = next := UScalar.eq_of_val_eq (by simpa [advanced] using hcounter)
  rw [same]
  apply proceed updated
  rw [hupdated, Slice.set_val_eq, List.map_set, hsum, hreduced, coeffValue,
    represented_at repr out.val index.val outBound old hold]


private theorem loop0_at (baseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    (hadd : ∀ a b, baseInst.add base a b ⦃ sum => repr sum = repr a + repr b ⦄)
    (hmul : ∀ a b, baseInst.mul base a b ⦃ product => repr product = repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (term next : Usize)
    (i : Nat) (c : R) (output : List R) (hout : out.val.map repr = output)
    (entry : (terms.val.map (fun p => (p.1.val, p.2.val.map repr)))[term.val]? = some (i, [c]))
    (indexBound : i < output.length) (advanced : next.val = term.val + 1)
    (post : Slice E → Prop)
    (proceed : ∀ updated : Slice E, updated.val.map repr =
      output.set i ((output[i]?).getD 0 + c * repr high) →
        FieldTower.Tower.mul_into_loop0 baseInst base updated terms high next
          ⦃ result => post result ⦄) :
    FieldTower.Tower.mul_into_loop0 baseInst base out terms high term ⦃ result => post result ⦄ := by
  rw [List.getElem?_map] at entry
  cases actual : terms.val[term.val]? with
  | none => simp [actual] at entry
  | some pair =>
    obtain ⟨index, coefficients⟩ := pair
    have represented : index.val = i ∧ coefficients.val.map repr = [c] := by
      simpa [actual] using entry
    have outWidth : out.val.length = output.length := by
      simpa using congrArg List.length hout
    have outBound : index.val < out.val.length := by
      simpa only [represented.1, outWidth] using indexBound
    refine loop0_step baseInst base repr hadd hmul out terms high term next index coefficients c
      actual represented.2 outBound advanced post ?_
    intro updated hupdate
    exact proceed updated (by simpa only [hout, represented.1] using hupdate)

/-- The generated quadratic loop applies each retained reduction coefficient to
its original position. Missing coefficients contribute zero. -/
theorem mul_into_loop0_spec [DecidableEq R]
    (BaseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    (hadd : ∀ a b, BaseInst.add base a b ⦃ sum => repr sum = repr a + repr b ⦄)
    (hmul : ∀ a b, BaseInst.mul base a b ⦃ product => repr product = repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (d₀ d₁ r₀ r₁ : R)
    (hout : out.val.map repr = [d₀, d₁])
    (hterms : terms.val.map (fun p => (p.1.val, p.2.val.map repr)) =
      TowerSpec.sparse [[r₀], [r₁]]) :
    FieldTower.Tower.mul_into_loop0 BaseInst base out terms high 0#usize
      ⦃ result => result.val.map repr = [d₀ + r₀ * repr high, d₁ + r₁ * repr high] ⦄ := by
  let represented := terms.val.map (fun p => (p.1.val, p.2.val.map repr))
  change represented = _ at hterms
  have lengthOf {rows : List (Nat × List R)} (shape : represented = rows) :
      terms.val.length = rows.length := by
    simpa only [represented, List.length_map] using congrArg List.length shape
  by_cases zero₀ : r₀ = 0 <;> by_cases zero₁ : r₁ = 0
  · have shape : represented = [] := by simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_done BaseInst base out terms high 0#usize (by simp [lengthOf shape]) _ ?_
    simpa [zero₀, zero₁, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] using hout
  · have shape : represented = [(1, [r₁])] := by
      simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_at BaseInst base repr hadd hmul out terms high 0#usize 1#usize 1 r₁
      [d₀, d₁] hout ?_ (by simp) (by simp) _ ?_
    · change represented[(0#usize).val]? = _
      rw [shape]
      simp
    · intro updated hupdate
      refine loop0_done BaseInst base updated terms high 1#usize (by simp [lengthOf shape]) _ ?_
      simpa [zero₀, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] using hupdate
  · have shape : represented = [(0, [r₀])] := by
      simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_at BaseInst base repr hadd hmul out terms high 0#usize 1#usize 0 r₀
      [d₀, d₁] hout ?_ (by simp) (by simp) _ ?_
    · change represented[(0#usize).val]? = _
      rw [shape]
      simp
    · intro updated hupdate
      refine loop0_done BaseInst base updated terms high 1#usize (by simp [lengthOf shape]) _ ?_
      simpa [zero₁, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] using hupdate
  · have shape : represented = [(0, [r₀]), (1, [r₁])] := by
      simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_at BaseInst base repr hadd hmul out terms high 0#usize 1#usize 0 r₀
      [d₀, d₁] hout ?_ (by simp) (by simp) _ ?_
    · change represented[(0#usize).val]? = _
      rw [shape]
      simp
    · intro afterFirst hfirst
      have firstOutput : afterFirst.val.map repr = [d₀ + r₀ * repr high, d₁] := by
        simpa using hfirst
      refine loop0_at BaseInst base repr hadd hmul afterFirst terms high 1#usize 2#usize 1 r₁
        _ firstOutput ?_ (by simp) (by simp) _ ?_
      · change represented[(1#usize).val]? = _
        rw [shape]
        simp
      · intro updated hupdate
        refine loop0_done BaseInst base updated terms high 2#usize (by simp [lengthOf shape]) _ ?_
        simpa using hupdate

#print axioms mul_into_loop0_spec

end FieldTowerVerification
