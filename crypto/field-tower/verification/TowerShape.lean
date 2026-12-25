import TowerSpec

namespace TowerSpec.Tower

universe u
variable {R : Type u}

theorem width_pos {t : Tower R} (h : t.Valid) : 0 < t.width := by
  induction t with
  | base => simp [width]
  | step lower coeffs ih =>
    have hk := h.2.1
    exact Nat.mul_pos (by omega) (ih h.1)

theorem pow_depth_le_width {t : Tower R} (h : t.Valid) : 2 ^ t.depth ≤ t.width := by
  induction t with
  | base => simp [depth, width]
  | step lower coeffs ih =>
    simpa [depth, width, Nat.pow_succ, Nat.mul_comm] using Nat.mul_le_mul h.2.1 (ih h.1)

theorem width_lt_step {lower : Tower R} {coeffs : List (List R)}
    (h : (Tower.step lower coeffs).Valid) : lower.width < (Tower.step lower coeffs).width := by
  have hd := h.2.1
  have hk : 1 < coeffs.length := by omega
  simpa [width] using Nat.mul_lt_mul_of_pos_right hk (width_pos h.1)

inductive IsPrefix (p : Tower R) : Tower R → Prop where
  | refl : IsPrefix p p
  | step {lower : Tower R} {coeffs : List (List R)} :
      IsPrefix p lower → IsPrefix p (.step lower coeffs)

theorem IsPrefix.width_le {p t : Tower R} (h : p.IsPrefix t) (ht : t.Valid) :
    p.width ≤ t.width := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => exact Nat.le_trans (ih ht.1) (Nat.le_of_lt (width_lt_step ht))

theorem IsPrefix.eq_of_width_eq {a b t : Tower R} (ha : a.IsPrefix t) (hb : b.IsPrefix t)
    (ht : t.Valid) (hw : a.width = b.width) : a = b := by
  induction t generalizing a b with
  | base =>
    cases ha
    cases hb
    rfl
  | step lower coeffs ih =>
    cases ha with
    | refl =>
      cases hb with
      | refl => rfl
      | step h =>
        have hlt := Nat.lt_of_le_of_lt (h.width_le ht.1) (width_lt_step ht)
        exact False.elim (Nat.ne_of_lt hlt hw.symm)
    | step h =>
      cases hb with
      | refl =>
        have hlt := Nat.lt_of_le_of_lt (h.width_le ht.1) (width_lt_step ht)
        exact False.elim (Nat.ne_of_lt hlt hw)
      | step h' => exact ih h h' ht.1 hw

end TowerSpec.Tower

#print axioms TowerSpec.Tower.width_pos
#print axioms TowerSpec.Tower.pow_depth_le_width
#print axioms TowerSpec.Tower.width_lt_step
#print axioms TowerSpec.Tower.IsPrefix.eq_of_width_eq
