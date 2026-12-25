import VectorProofs

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R] [DecidableEq R]

private theorem scale_loop_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (scalar : E)
    (wide out : Slice E) (shape : wide.val.length = out.val.length)
    (vs : P scalar) (vw : AllCoeffs P wide.val) (i : Usize)
    (valid : AllCoeffs P (out.val.take i.val))
    (filled : ∀ j < i.val, (out.val.map repr)[j]? = (wide.val.map (fun v => repr scalar * repr v))[j]?) :
    FieldTower.Tower.scale_loop base b scalar wide out i ⦃ result =>
      result.val.length = out.val.length ∧ AllCoeffs P result.val ∧ result.val.map repr = wide.val.map (fun v => repr scalar * repr v) ⦄ := by
  let expected := wide.val.map (fun v => repr scalar * repr v)
  have hlen : expected.length = out.val.length := by simp [expected, shape]
  rw [FieldTower.Tower.scale_loop.eq_1]
  by_cases more : i.val < out.val.length
  · rw [ite_eq_left (show i < out.len from more)]
    have iw : i.val < wide.val.length := by omega
    apply spec_bind (Slice.index_usize_spec wide i iw)
    intro value hv
    apply spec_bind (laws.mul scalar value vs (by rw [hv]; exact vw _ (List.getElem_mem iw)))
    rintro product ⟨v, hp⟩
    apply slice_write_next_spec out i product more
    intro j hj
    have same : (out.set i product).val.length = out.val.length := by simp
    have correct : expected[i.val]? = some (repr product) := by
      simp [expected, List.getElem?_eq_getElem iw, hv, hp]
    have nextFilled := slice_set_repr_prefix out i product repr expected more correct filled
    have recursive := scale_loop_spec base b repr laws scalar wide (out.set i product)
      (shape.trans same.symm) vs vw j (by rw [hj]; exact filled_next v more valid)
      (by simpa only [hj] using nextFilled)
    simpa only [same] using recursive
  · rw [ite_eq_right (show ¬ i < out.len from more)]
    apply (spec_ok _).mpr
    refine ⟨rfl, by simpa [List.take_of_length_le (Nat.le_of_not_gt more)] using valid,
      slice_repr_eq_of_filled out repr expected hlen ?_⟩
    intro j hj
    exact filled j (by omega)
termination_by out.val.length - i.val
decreasing_by simp; omega

theorem scale_matches (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (scalar : E)
    (wide out : Slice E) (shape : wide.val.length = out.val.length)
    (vs : P scalar) (vw : AllCoeffs P wide.val) :
    FieldTower.Tower.scale base base.corecloneCloneInst base.corecmpPartialEqInst
      b scalar wide out ⦃ result =>
        result.val.length = out.val.length ∧ AllCoeffs P result.val ∧ result.val.map repr = wide.val.map (fun v => repr scalar * repr v) ⦄ :=
  scale_loop_spec base b repr laws scalar wide out shape vs vw 0#usize (by simp [AllCoeffs]) (by simp)

end FieldTowerVerification
