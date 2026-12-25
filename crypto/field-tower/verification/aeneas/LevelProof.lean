import DescriptorSpec

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v
variable {B : Type u} {E : Type v}

theorem saturating_width_spec (a b : Usize) :
    FieldTower.saturating_width a b ⦃ result =>
      result.val = min Usize.max (a.val * b.val) ⦄ := by
  have h := Usize.checked_mul_bv_spec a b
  unfold FieldTower.saturating_width
  simp only [lift, Aeneas.Std.bind_ok]
  cases hm : Usize.checked_mul a b with
  | none =>
    rw [hm] at h
    apply (spec_ok _).mpr
    rw [Nat.min_eq_left (Nat.le_of_lt h)]
    exact Usize.ofNatCore_val_eq _
  | some result =>
    rw [hm] at h
    exact (spec_ok _).mpr (h.2.1.trans (Nat.min_eq_right h.1).symm)

theorem saturating_products_spec (a b : U128) :
    FieldTower.saturating_products a b ⦃ result =>
      result.val = min U128.max (a.val * b.val) ⦄ := by
  have h := U128.checked_mul_bv_spec a b
  unfold FieldTower.saturating_products
  simp only [lift, Aeneas.Std.bind_ok]
  cases hm : U128.checked_mul a b with
  | none =>
    rw [hm] at h
    apply (spec_ok _).mpr
    rw [Nat.min_eq_left (Nat.le_of_lt h)]
    rw [U128.max_eq]
    decide
  | some result =>
    rw [hm] at h
    exact (spec_ok _).mpr (h.2.1.trans (Nat.min_eq_right h.1).symm)

private theorem level_loop_spec (index : alloc.vec.Vec FieldTower.LevelIndex)
    (width i : Usize) :
    FieldTower.Tower.level_loop index width i ⦃ result =>
      let expected := scanIndex width.val i.val ((representedIndex index).drop i.val)
      match result with
      | .Ok (t, n, products) => expected = some (t.val, n.val, products.val)
      | .Err error => error = .InvalidOperandWidth ∧ expected = none ⦄ := by
  rw [FieldTower.Tower.level_loop.eq_1]
  by_cases hi : i.val < index.val.length
  · rw [ite_eq_left (show i < index.len by simpa using hi), alloc.vec.Vec.index_slice_index]
    apply spec_bind (alloc.vec.Vec.index_usize_spec index i hi)
    intro entry hentry
    have hdrop : (representedIndex index).drop i.val =
        (entry.width.val, entry.degree.val, entry.products.val) :: (representedIndex index).drop (i.val + 1) := by
      rw [representedIndex, ← List.map_drop, List.drop_eq_getElem_cons hi, ← hentry,
        List.map_cons, List.map_drop]
    have hbound : i.val + (1#usize).val ≤ Usize.max := by
      have hsize := index.slice.property
      change index.val.length ≤ Usize.max at hsize
      simpa using Nat.le_trans hi hsize
    by_cases hwidth : entry.width = width
    · rw [ite_eq_left hwidth]
      apply spec_bind (Usize.add_spec hbound)
      intro next hnext
      have hn : next.val = i.val + 1 := by simpa using hnext
      apply (spec_ok _).mpr
      simp [hdrop, scanIndex, hwidth, hn]
    · rw [ite_eq_right hwidth]
      apply spec_bind (Usize.add_spec hbound)
      intro next hnext
      have hn : next.val = i.val + 1 := by simpa using hnext
      have hne : entry.width.val ≠ width.val := fun eq => hwidth (UScalar.eq_of_val_eq eq)
      apply spec_mono (level_loop_spec index width next)
      intro result hresult
      cases result <;> simpa [hdrop, scanIndex, hne, hn] using hresult
  · rw [ite_eq_right (show ¬ i < index.len by simpa using hi)]
    apply (spec_ok _).mpr
    have hdrop : (representedIndex index).drop i.val = [] := by
      apply List.drop_of_length_le
      simpa [representedIndex] using Nat.le_of_not_gt hi
    simp [hdrop, scanIndex]
termination_by index.val.length - i.val
decreasing_by omega

/-- Lookup returns the cached triple at the first matching entry, or the
specified width error. The base width always has priority. -/
theorem level_matches_spec (base : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (operandWidth : Usize) :
    FieldTower.Tower.level base base.corecloneCloneInst base.corecmpPartialEqInst
      self operandWidth ⦃ result =>
        let expected := cachedLevel self.width.val operandWidth.val (representedIndex self.index)
        match result with
        | .Ok (t, n, products) => expected = some (t.val, n.val, products.val)
        | .Err error => error = .InvalidOperandWidth ∧ expected = none ⦄ := by
  unfold FieldTower.Tower.level
  by_cases hwidth : operandWidth = self.width
  · rw [ite_eq_left hwidth]
    apply (spec_ok _).mpr
    simp [cachedLevel, hwidth]
  · rw [ite_eq_right hwidth]
    have hne : operandWidth.val ≠ self.width.val := fun eq => hwidth (UScalar.eq_of_val_eq eq)
    apply spec_mono (level_loop_spec self.index operandWidth 0#usize)
    intro result hresult
    cases result <;> simpa [cachedLevel, hne] using hresult

end FieldTowerVerification
