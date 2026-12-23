import TowerLaws
import TowerShape
import TowerBlocks

namespace TowerSpec

universe u

/-- A map of coefficient rings that preserves the indicated ring operations. -/
structure RingMap (R S : Type u) [Lean.Grind.CommRing R] [Lean.Grind.CommRing S] where
  toFun : R → S
  map_zero : toFun 0 = 0
  map_one : toFun 1 = 1
  map_add : ∀ a b, toFun (a + b) = toFun a + toFun b
  map_mul : ∀ a b, toFun (a * b) = toFun a * toFun b
  map_neg : ∀ a, toFun (-a) = -toFun a

namespace Tower

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

/-- Evaluate low-first coefficients at successive generators in a target ring. -/
def eval (t : Tower R) (f : RingMap R S) (x : Nat → S) (xs : List R) : S :=
  match t with
  | .base => f.toFun (xs.headD 0)
  | .step lower rows =>
    TowerLaws.evalFrom (x lower.depth) 0
      ((blocks lower.width rows.length xs).map (fun row => lower.eval f x row))

/-- The generators satisfy the monic relation at each layer. -/
def Realizes (t : Tower R) (f : RingMap R S) (x : Nat → S) : Prop :=
  match t with
  | .base => True
  | .step lower rows =>
    lower.Realizes f x ∧
      (x lower.depth) ^ rows.length =
        TowerLaws.evalFrom (x lower.depth) 0 (rows.map (fun row => lower.eval f x row))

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
  | step lower rows ih =>
    have widths :
        ∀ row ∈ List.replicate rows.length (List.replicate lower.width (0 : R)),
          row.length = lower.width := by
      intro row member
      rw [(List.mem_replicate.mp member).2, List.length_replicate]
    have zeroRows :
        blocks lower.width rows.length (List.replicate (rows.length * lower.width) (0 : R)) =
          List.replicate rows.length (List.replicate lower.width 0) := by
      simpa only [List.length_replicate, List.flatten_replicate_replicate]
        using blocks_of_rows widths
    rw [width, eval, zeroRows, List.map_replicate, ih]
    exact evalFrom_zeros _ _ _

/-- Padding a full lower value with higher zero blocks preserves its evaluation. -/
theorem eval_step_pad (lower : Tower R) (rows : List (List R))
    (f : RingMap R S) (x : Nat → S) {xs : List R}
    (hxs : xs.length = lower.width) (hrows : 0 < rows.length) :
    (Tower.step lower rows).eval f x
        (xs ++ List.replicate ((Tower.step lower rows).width - lower.width) 0) =
      lower.eval f x xs := by
  have count : rows.length = (rows.length - 1) + 1 := by omega
  have padding : (Tower.step lower rows).width - lower.width =
      (rows.length - 1) * lower.width := by
    calc
      rows.length * lower.width - lower.width =
          ((rows.length - 1) + 1) * lower.width - lower.width :=
        congrArg (fun n => n * lower.width - lower.width) count
      _ = _ := by rw [Nat.succ_mul, Nat.add_sub_cancel]
  have chunks :
      blocks lower.width rows.length (xs ++ List.replicate ((rows.length - 1) * lower.width) 0) =
        xs :: List.replicate (rows.length - 1) (List.replicate lower.width 0) := by
    rw [← hxs]
    exact (congrArg (fun n => blocks xs.length n
      (xs ++ List.replicate ((rows.length - 1) * xs.length) 0)) count).trans (blocks_pad _)
  rw [padding, eval, chunks, List.map_cons, List.map_replicate, eval_zero, TowerLaws.evalFrom,
    evalFrom_zeros]
  rw [Lean.Grind.Semiring.pow_zero, Lean.Grind.Semiring.mul_one, Lean.Grind.Semiring.add_zero]

/-- The same padding law holds along a chain of valid layers. -/
theorem IsPrefix.eval_pad {p t : Tower R} (prefixRel : p.IsPrefix t) (ht : t.Valid)
    (f : RingMap R S) (x : Nat → S) {xs : List R} (hxs : xs.length = p.width) :
    t.eval f x (xs ++ List.replicate (t.width - p.width) 0) = p.eval f x xs := by
  induction prefixRel with
  | refl => simp
  | @step lower rows prefixRel ih =>
    have lowerLe : p.width ≤ lower.width := prefixRel.width_le ht.1
    have upperLe : lower.width ≤ (Tower.step lower rows).width :=
      Nat.le_of_lt (width_lt_step ht)
    let lowerInput := xs ++ List.replicate (lower.width - p.width) (0 : R)
    have lowerLength : lowerInput.length = lower.width := by
      simp only [lowerInput, List.length_append, List.length_replicate, hxs]
      omega
    have combine :
        xs ++ List.replicate ((Tower.step lower rows).width - p.width) 0 =
          lowerInput ++ List.replicate ((Tower.step lower rows).width - lower.width) 0 := by
      dsimp only [lowerInput]
      rw [List.append_assoc, List.replicate_append_replicate]
      congr 2
      omega
    have nonempty : 0 < rows.length := by
      have degree := ht.2.1
      omega
    rw [combine, eval_step_pad lower rows f x lowerLength nonempty]
    exact ih ht.1

#print axioms eval_zero
#print axioms eval_step_pad
#print axioms IsPrefix.eval_pad

end Tower
end TowerSpec
