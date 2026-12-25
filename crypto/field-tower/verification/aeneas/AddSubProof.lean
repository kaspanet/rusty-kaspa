import VectorProofs

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R] [DecidableEq R]

private theorem add_sub_loop_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (subtract : Bool)
    (x y out : Slice E) (hx : x.val.length = out.val.length) (hy : y.val.length = out.val.length)
    (vx : AllCoeffs P x.val) (vy : AllCoeffs P y.val)
    (i : Usize)
    (valid : AllCoeffs P (out.val.take i.val))
    (filled : ∀ j < i.val, (out.val.map repr)[j]? =
      (List.zipWith (if subtract then (· - ·) else (· + ·)) (x.val.map repr) (y.val.map repr))[j]?) :
    FieldTower.Tower.add_sub_loop base b subtract x y out i ⦃ result =>
      result.val.length = out.val.length ∧ AllCoeffs P result.val ∧ result.val.map repr =
        List.zipWith (if subtract then (· - ·) else (· + ·)) (x.val.map repr) (y.val.map repr) ⦄ := by
  let expected := List.zipWith (if subtract then (· - ·) else (· + ·)) (x.val.map repr) (y.val.map repr)
  have hlen : expected.length = out.val.length := by simp [expected, hx, hy]
  rw [FieldTower.Tower.add_sub_loop.eq_1]
  by_cases more : i.val < out.val.length
  · rw [ite_eq_left (show i < out.len from more)]
    have hxi : i.val < x.val.length := by omega
    have hyi : i.val < y.val.length := by omega
    have hzi : i.val < expected.length := by omega
    have compute :
        (if subtract then do
          let a ← x.index_usize i
          let c ← y.index_usize i
          base.sub b a c
        else do
          let a ← x.index_usize i
          let c ← y.index_usize i
          base.add b a c) ⦃ c => P c ∧ repr c = expected[i.val] ⦄ := by
      cases subtract <;> simp only [Bool.false_eq_true, ite_false, ite_true]
      · apply spec_bind (Slice.index_usize_spec x i hxi)
        intro a ha
        apply spec_bind (Slice.index_usize_spec y i hyi)
        intro c hc
        apply spec_mono (laws.add a c (by rw [ha]; exact vx _ (List.getElem_mem hxi))
          (by rw [hc]; exact vy _ (List.getElem_mem hyi)))
        intro value hv
        simpa [ha, hc, expected, List.getElem_zipWith] using hv
      · apply spec_bind (Slice.index_usize_spec x i hxi)
        intro a ha
        apply spec_bind (Slice.index_usize_spec y i hyi)
        intro c hc
        apply spec_mono (laws.sub a c (by rw [ha]; exact vx _ (List.getElem_mem hxi))
          (by rw [hc]; exact vy _ (List.getElem_mem hyi)))
        intro value hv
        simpa [ha, hc, expected, List.getElem_zipWith] using hv
    apply spec_bind compute
    rintro value ⟨v, hv⟩
    apply slice_write_next_spec out i value more
    intro j hj
    have same : (out.set i value).val.length = out.val.length := by simp
    have correct : expected[i.val]? = some (repr value) := by
      rw [List.getElem?_eq_getElem hzi, hv]
    have nextFilled := slice_set_repr_prefix out i value repr expected more correct filled
    have recursive := add_sub_loop_spec base b repr laws subtract x y (out.set i value)
      (hx.trans same.symm) (hy.trans same.symm) vx vy j (by rw [hj]; exact filled_next v more valid)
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

theorem add_sub_matches (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (subtract : Bool)
    (x y out : Slice E) (hx : x.val.length = out.val.length) (hy : y.val.length = out.val.length)
    (vx : AllCoeffs P x.val) (vy : AllCoeffs P y.val) :
    FieldTower.Tower.add_sub base base.corecloneCloneInst base.corecmpPartialEqInst
      b subtract x y out ⦃ result =>
        result.val.length = out.val.length ∧ AllCoeffs P result.val ∧ result.val.map repr =
          List.zipWith (if subtract then (· - ·) else (· + ·)) (x.val.map repr) (y.val.map repr) ⦄ :=
  add_sub_loop_spec base b repr laws subtract x y out hx hy vx vy 0#usize (by simp [AllCoeffs]) (by simp)

end FieldTowerVerification
