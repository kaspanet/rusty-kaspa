import TowerLaws
import TowerShape
import TowerBlocks

namespace TowerSpec.Tower

universe u
variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

private theorem evalFrom_zeros (X : S) (start count : Nat) :
    TowerLaws.evalFrom X start (List.replicate count 0) = 0 := by
  induction count generalizing start with
  | zero => rfl
  | succ count ih =>
    simp only [List.replicate_succ, TowerLaws.evalFrom, ih]
    rw [Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero]

theorem eval_zero (t : Tower R) (f : RingMap R S) (x : Nat → S) :
    t.eval f x (List.replicate t.width 0) = 0 := by
  induction t with
  | base => exact f.map_zero
  | step lower coeffs ih =>
    have widths :
        ∀ block ∈ List.replicate coeffs.length (List.replicate lower.width (0 : R)),
          block.length = lower.width := by
      intro block member
      rw [(List.mem_replicate.mp member).2, List.length_replicate]
    have zeroBlocks :
        blocks lower.width coeffs.length (List.replicate (coeffs.length * lower.width) (0 : R)) =
          List.replicate coeffs.length (List.replicate lower.width 0) := by
      simpa only [List.length_replicate, List.flatten_replicate_replicate]
        using blocks_of_flatten widths
    rw [width, eval, zeroBlocks, List.map_replicate, ih]
    exact evalFrom_zeros _ _ _

/-- Padding a full lower value with higher zero blocks preserves its evaluation. -/
theorem eval_step_pad (lower : Tower R) (coeffs : List (List R))
    (f : RingMap R S) (x : Nat → S) {xs : List R}
    (hxs : xs.length = lower.width) (positiveDegree : 0 < coeffs.length) :
    (Tower.step lower coeffs).eval f x
        (xs ++ List.replicate ((Tower.step lower coeffs).width - lower.width) 0) =
      lower.eval f x xs := by
  have count : coeffs.length = (coeffs.length - 1) + 1 := by omega
  have padding : (Tower.step lower coeffs).width - lower.width =
      (coeffs.length - 1) * lower.width := by
    calc
      coeffs.length * lower.width - lower.width =
          ((coeffs.length - 1) + 1) * lower.width - lower.width :=
        congrArg (fun n => n * lower.width - lower.width) count
      _ = _ := by rw [Nat.succ_mul, Nat.add_sub_cancel]
  have chunks :
      blocks lower.width coeffs.length (xs ++ List.replicate ((coeffs.length - 1) * lower.width) 0) =
        xs :: List.replicate (coeffs.length - 1) (List.replicate lower.width 0) := by
    rw [← hxs]
    exact (congrArg (fun n => blocks xs.length n
      (xs ++ List.replicate ((coeffs.length - 1) * xs.length) 0)) count).trans (blocks_pad _)
  rw [padding, eval, chunks, List.map_cons, List.map_replicate, eval_zero, TowerLaws.evalFrom,
    evalFrom_zeros]
  rw [Lean.Grind.Semiring.pow_zero, Lean.Grind.Semiring.mul_one, Lean.Grind.Semiring.add_zero]

/-- The same padding law holds along a chain of valid layers. -/
theorem IsPrefix.eval_pad {p t : Tower R} (prefixRel : p.IsPrefix t) (ht : t.Valid)
    (f : RingMap R S) (x : Nat → S) {xs : List R} (hxs : xs.length = p.width) :
    t.eval f x (xs ++ List.replicate (t.width - p.width) 0) = p.eval f x xs := by
  induction prefixRel with
  | refl => simp
  | @step lower coeffs prefixRel ih =>
    have lowerLe : p.width ≤ lower.width := prefixRel.width_le ht.1
    have upperLe : lower.width ≤ (Tower.step lower coeffs).width :=
      Nat.le_of_lt (width_lt_step ht)
    let lowerInput := xs ++ List.replicate (lower.width - p.width) (0 : R)
    have lowerLength : lowerInput.length = lower.width := by
      simp only [lowerInput, List.length_append, List.length_replicate, hxs]
      omega
    have combine :
        xs ++ List.replicate ((Tower.step lower coeffs).width - p.width) 0 =
          lowerInput ++ List.replicate ((Tower.step lower coeffs).width - lower.width) 0 := by
      dsimp only [lowerInput]
      rw [List.append_assoc, List.replicate_append_replicate]
      congr 2
      omega
    have nonempty : 0 < coeffs.length := by
      have degree := ht.2.1
      omega
    rw [combine, eval_step_pad lower coeffs f x lowerLength nonempty]
    exact ih ht.1

#print axioms eval_zero
#print axioms eval_step_pad
#print axioms IsPrefix.eval_pad

end TowerSpec.Tower
