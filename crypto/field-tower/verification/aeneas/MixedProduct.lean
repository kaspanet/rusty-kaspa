import TowerUnique

namespace FieldTowerVerification

open TowerSpec

universe w
variable {R : Type w}

theorem prefix_width_dvd {p q : Tower R} (h : p.IsPrefix q) : p.width ∣ q.width := by
  induction h with
  | refl => exact Nat.dvd_refl _
  | @step lower coeffs _ ih => exact Nat.dvd_trans ih (Nat.dvd_mul_left _ _)

variable [Lean.Grind.CommRing R]

/-- Each aligned block of the wider operand was multiplied in the narrower tower. -/
def BlockProducts (p : Tower R) (short wide result : List R) (start : Nat) : Prop :=
  ∀ i : Nat, start ≤ i → p.width ∣ i → i + p.width ≤ wide.length →
    ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S),
      p.Realizes f g →
        p.eval f g ((result.drop i).take p.width) =
          p.eval f g short * p.eval f g ((wide.drop i).take p.width)

private theorem product_blocks_take {p : Tower R} {short wide result : List R} {len : Nat}
    (h : BlockProducts p short wide result 0) :
    BlockProducts p short (wide.take len) (result.take len) 0 := by
  intro i hi hd hb S _ f g model
  simp only [List.length_take] at hb
  have hx (xs : List R) : ((xs.take len).drop i).take p.width = (xs.drop i).take p.width := by
    rw [List.drop_take, List.take_take, Nat.min_eq_left (by omega)]
  rw [hx, hx]
  exact h i hi hd (by omega) S f g model

private theorem product_blocks_drop {p : Tower R} {short wide result : List R} {len : Nat}
    (h : BlockProducts p short wide result 0) (div : p.width ∣ len) (fits : len ≤ wide.length) :
    BlockProducts p short (wide.drop len) (result.drop len) 0 := by
  intro i _ hd hb S _ f g model
  simp only [List.length_drop] at hb
  rw [List.drop_drop, List.drop_drop]
  exact h (len + i) (by omega) (Nat.dvd_add div hd) (by omega) S f g model

/-- A short element is constant in every higher generator. Consequently
block multiplication agrees with the quotient product at any higher level. -/
theorem mixed_product_eval {p q : Tower R} (hpq : p.IsPrefix q) (hq : q.Valid)
    (short wide result : List R) (hw : wide.length = q.width) (hz : result.length = q.width)
    (prod : BlockProducts p short wide result 0)
    {S : Type w} [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S)
    (model : q.Realizes f g) :
    q.eval f g result = p.eval f g short * q.eval f g wide := by
  induction hpq generalizing wide result with
  | refl =>
    have := prod 0 (by omega) (Nat.dvd_zero _) (by omega) S f g model
    rwa [List.drop_zero, List.drop_zero, List.take_of_length_le (Nat.le_of_eq hz), List.take_of_length_le (Nat.le_of_eq hw)] at this
  | @step lower coeffs pr ih =>
    have scale (n start : Nat) (a z : List R) (ha : a.length = n * lower.width)
        (hc : z.length = n * lower.width) (hprod : BlockProducts p short a z 0) :
        TowerLaws.evalFrom (g lower.depth) start ((blocks lower.width n z).map (lower.eval f g)) =
          p.eval f g short *
            TowerLaws.evalFrom (g lower.depth) start ((blocks lower.width n a).map (lower.eval f g)) := by
      induction n generalizing a z start with
      | zero => simp [blocks, TowerLaws.evalFrom, Lean.Grind.Semiring.mul_zero]
      | succ n step =>
        rw [Nat.succ_mul] at ha hc
        have head := ih hq.1 (a.take lower.width) (z.take lower.width)
          (by rw [List.length_take]; omega) (by rw [List.length_take]; omega)
          (product_blocks_take hprod) model.1
        have tail := step (start+1) (a.drop lower.width) (z.drop lower.width)
          (by rw [List.length_drop]; omega) (by rw [List.length_drop]; omega)
          (product_blocks_drop hprod (prefix_width_dvd pr) (by omega))
        simp only [blocks, List.map_cons, TowerLaws.evalFrom, head, tail]
        grind
    exact scale coeffs.length 0 wide result hw hz prod

end FieldTowerVerification
