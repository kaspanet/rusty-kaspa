import BaseSpec

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop} [Lean.Grind.CommRing R] [DecidableEq R]

theorem resize_zero_spec (base : FieldTower.Base B E) (b : B) (repr : E → R)
    (laws : CanonicalArithmetic base b repr P) (xs : Vec E) (n : Usize) (z : E)
    (hn : xs.val.length ≤ n.val) (hz : repr z = 0) (valid : P z) :
    alloc.vec.Vec.resize base.corecloneCloneInst xs n z ⦃ ys =>
      ys.val.map repr = xs.val.map repr ++ List.replicate (n.val - xs.val.length) 0 ⦄ := by
  rw [alloc.vec.Vec.resize, ite_eq_right (by exact Nat.not_lt_of_ge hn)]
  apply spec_bind (laws.clone z valid)
  rintro z' ⟨_, hz'⟩
  simp [List.resize, List.take_of_length_le hn, hz', hz]

theorem repeat_repr_spec (base : FieldTower.Base B E) (b : B) (repr : E → R)
    (laws : CanonicalArithmetic base b repr P) (e : E) (n : Usize) (valid : P e) :
    alloc.vec.from_elem_global base.corecloneCloneInst e n ⦃ xs =>
      xs.val.map repr = List.replicate n.val (repr e) ∧ xs.val.length = n.val ⦄ := by
  unfold alloc.vec.from_elem_global alloc.vec.from_elem List.clone
  have hclone : ∀ i (hi : i < (List.replicate n.val e).length),
      base.corecloneCloneInst.clone (List.replicate n.val e)[i] ⦃ x => repr x = repr e ⦄ := by
    intro i hi
    simpa using spec_mono (laws.clone e valid) (fun _ h => h.2)
  apply spec_bind (List.mapM_with_length_spec hclone)
  intro xs hxs
  apply (spec_ok _).mpr
  simp only [alloc.vec.Vec.from_val]
  change xs.val.map repr = List.replicate n.val (repr e) ∧ xs.val.length = n.val
  have hlength : xs.val.length = n.val := by simpa using xs.property
  refine ⟨?_, hlength⟩
  apply List.ext_getElem
  · simp [hlength]
  · intro i hi hj
    simpa using hxs i (by simpa using hi)

theorem vec_index_spec {A : Type v} (xs : Vec A) (i : Usize) (hi : i.val < xs.val.length) :
    alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice A) xs i
      ⦃ x => x = xs.val[i.val] ⦄ :=
  Slice.index_usize_spec xs.slice i hi

theorem slice_write_spec {A : Type v} {F : Type u}
    (xs : Slice A) (i : Usize) (e : A) (hi : i.val < xs.length)
    (next : Slice A → Result F) {post : F → Prop}
    (hnext : next (xs.set i e) ⦃ post ⦄) :
    (do
      let (old, setter) ← xs.index_mut_usize i
      let ys ← (setter old).update i e
      next ys) ⦃ post ⦄ := by
  apply spec_bind (Slice.index_mut_usize_spec xs i hi)
  rintro ⟨old, setter⟩ hpair
  change old = xs.val[i.val]'hi ∧ setter = xs.set i at hpair
  rw [hpair.1, hpair.2, Aeneas.Std.uncurry_apply_pair]
  have unchanged : xs.set i (xs.val[i.val]'hi) = xs :=
    (Slice.eq_iff _ _).mpr (by rw [Slice.set_val_eq, List.set_getElem_self])
  rw [unchanged]
  apply spec_bind (Slice.update_spec xs i e hi)
  intro ys hys
  simpa only [hys] using hnext

theorem slice_write_next_spec {A : Type v} {F : Type u}
    (xs : Slice A) (i : Usize) (e : A) (hi : i.val < xs.val.length)
    (next : Slice A → Usize → Result F) {post : F → Prop}
    (hnext : ∀ j : Usize, j.val = i.val + 1 → next (xs.set i e) j ⦃ post ⦄) :
    (do
      let (old, setter) ← xs.index_mut_usize i
      let ys ← (setter old).update i e
      let j ← i + 1#usize
      next ys j) ⦃ post ⦄ := by
  apply slice_write_spec xs i e hi
  have fits := xs.property
  have inc : i.val + (1#usize).val ≤ Usize.max := by
    change i.val + 1 ≤ Usize.max
    omega
  apply spec_bind (Usize.add_spec inc)
  intro j hj
  exact hnext j (by simpa using hj)

theorem slice_set_repr_prefix {A : Type v} {T : Type w}
    (out : Slice A) (i : Usize) (value : A) (repr : A → T) (expected : List T)
    (hi : i.val < out.val.length) (correct : expected[i.val]? = some (repr value))
    (filled : ∀ j < i.val, (out.val.map repr)[j]? = expected[j]?) :
    ∀ j < i.val + 1, ((out.set i value).val.map repr)[j]? = expected[j]? := by
  intro j hj
  rw [Slice.set_val_eq, List.getElem?_map]
  by_cases same : j = i.val
  · subst j
    rw [List.getElem?_set_self hi, Option.map_some, correct]
  · rw [List.getElem?_set_ne (Ne.symm same), ← List.getElem?_map]
    exact filled j (by omega)

theorem slice_repr_eq_of_filled {A : Type v} {T : Type w}
    (out : Slice A) (repr : A → T) (expected : List T) (shape : expected.length = out.val.length)
    (filled : ∀ i < out.val.length, (out.val.map repr)[i]? = expected[i]?) :
    out.val.map repr = expected := by
  apply List.ext_getElem?
  intro j
  by_cases hj : j < out.val.length
  · exact filled j hj
  · rw [List.getElem?_eq_none (by simpa using Nat.le_of_not_gt hj),
      List.getElem?_eq_none (by rw [shape]; omega)]

/-- Each write extends the initialized prefix. The tail can contain arbitrary
data from an earlier operation or a partially failed decode. -/
theorem filled_next {xs : Slice E} {i : Usize} {x : E} (hx : P x)
    (hi : i.val < xs.val.length) (filled : AllCoeffs P (xs.val.take i.val)) :
    AllCoeffs P ((xs.set i x).val.take (i.val + 1)) := by
  rw [Slice.set_val_eq, List.take_add_one, List.getElem?_set_self hi, List.take_set_of_le (by omega)]
  intro y hy
  rcases List.mem_append.mp hy with h | h
  · exact filled y h
  · simpa using (show y = x from by simpa using h) ▸ hx

private theorem zero_fill_loop_spec (base : FieldTower.Base B E) (b : B) (repr : E → R)
    (laws : CanonicalArithmetic base b repr P) (out : Slice E) (i : Usize)
    (valid : AllCoeffs P (out.val.take i.val))
    (filled : ∀ j < i.val, (out.val.map repr)[j]? = (List.replicate out.val.length (0 : R))[j]?) :
    FieldTower.Tower.zero_fill_loop base b out i ⦃ result =>
      result.val.length = out.val.length ∧ AllCoeffs P result.val ∧ result.val.map repr = List.replicate out.val.length 0 ⦄ := by
  rw [FieldTower.Tower.zero_fill_loop.eq_1]
  by_cases hi : i.val < out.val.length
  · rw [ite_eq_left (show i < out.len from hi)]
    apply spec_bind laws.zero
    rintro zero ⟨vz, hz⟩
    apply slice_write_next_spec out i zero hi
    intro j hj
    have same : (out.set i zero).val.length = out.val.length := by simp
    have correct : (List.replicate out.val.length (0 : R))[i.val]? = some (repr zero) := by
      rw [List.getElem?_replicate, ite_eq_left hi, hz]
    have nextFilled : ∀ k < j.val,
        ((out.set i zero).val.map repr)[k]? = (List.replicate (out.set i zero).val.length (0 : R))[k]? := by
      rw [same, hj]
      exact slice_set_repr_prefix out i zero repr _ hi correct filled
    simpa only [same] using zero_fill_loop_spec base b repr laws (out.set i zero) j (by rw [hj]; exact filled_next vz hi valid) nextFilled
  · rw [ite_eq_right (show ¬ i < out.len from hi)]
    apply (spec_ok _).mpr
    refine ⟨rfl, by simpa [List.take_of_length_le (Nat.le_of_not_gt hi)] using valid, slice_repr_eq_of_filled out repr _ (by simp) ?_⟩
    intro j hj
    exact filled j (by omega)
termination_by out.val.length - i.val
decreasing_by simp; omega

theorem zero_fill_matches (base : FieldTower.Base B E) (b : B) (repr : E → R)
    (laws : CanonicalArithmetic base b repr P) (out : Slice E) :
    FieldTower.Tower.zero_fill base base.corecloneCloneInst base.corecmpPartialEqInst b out ⦃ result =>
      result.val.length = out.val.length ∧ AllCoeffs P result.val ∧ result.val.map repr = List.replicate out.val.length 0 ⦄ :=
  zero_fill_loop_spec base b repr laws out 0#usize (by simp [AllCoeffs]) (by simp)

end FieldTowerVerification
