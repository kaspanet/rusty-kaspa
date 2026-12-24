import TowerDescriptor
import TowerUnique

namespace TowerSpec

/-! ## Squaring X over F₅ with X² = 2

The list `[a, b]` represents a + bX. The expected square of `[0, 1]` is `[2, 0]`.
-/

-- Over F₅ the rule X² = 2 has no root in the base ring. Evaluations must
-- allow extension rings for the product specification to say anything here.
private def fin5Tower : Tower (Fin 5) := .step .base [[2], [0]]
private def X : fin5Tower.Element := ⟨[0, 1], rfl⟩
private theorem fin5_valid : fin5Tower.Valid := by
  simp [fin5Tower, Tower.Valid, Tower.width]

example : Tower.fromFlat [(2, [2, 0])] = some fin5Tower := rfl
example : ∀ x : Fin 5, x ^ 2 ≠ 2 := by decide

-- Check both what the algorithm returns and which answers the specification accepts.
private theorem fin5_square : (fin5Tower.multiply fin5_valid X X).val = [2, 0] := by decide

example (result : List (Fin 5)) :
    fin5Tower.CorrectProduct [0, 1] [0, 1] result ↔ result = [2, 0] := by
  rw [← fin5_square]
  exact Tower.correctProduct_iff_eq_multiply fin5Tower fin5_valid X X result

-- Evaluation alone ignores a trailing entry. The width check rejects it.
example {S : Type} [Lean.Grind.CommRing S] (f : RingMap (Fin 5) S) (x : Nat → S) :
    fin5Tower.eval f x [2, 0, 1] = fin5Tower.eval f x [2, 0] := rfl

example : ¬ fin5Tower.CorrectProduct [0, 1] [0, 1] [2, 0, 1] := by
  simp [Tower.CorrectProduct, fin5Tower, Tower.width]

/-! ## Coefficient order in two quadratic layers -/

private def fin9Tower : Tower (Fin 9) :=
  .step (.step .base [[0], [0]]) [[1, 1], [0, 0]]

private def fin9Map : RingMap (Fin 9) (Fin 9) where
  toFun := id
  map_zero := rfl
  map_one := rfl
  map_add := fun _ _ => rfl
  map_mul := fun _ _ => rfl
  map_neg := fun _ => rfl

private def fin9Generators (i : Nat) : Fin 9 := if i = 0 then 3 else 2

theorem fin9_fromFlat :
    Tower.fromFlat [(2, [0, 0]), (2, [1, 1, 0, 0])] = some fin9Tower := rfl

theorem fin9_realizes : fin9Tower.Realizes fin9Map fin9Generators := by
  simp only [fin9Tower, Tower.Realizes, Tower.depth, List.length_cons, List.length_nil]
  decide

theorem fin9_eval_forward : fin9Tower.eval fin9Map fin9Generators [1, 2, 3, 4] = 1 := by decide

theorem fin9_eval_reverse : fin9Tower.eval fin9Map fin9Generators [4, 3, 2, 1] = 5 := by decide

universe u

/-- The four coefficients are ordered as 1, x, y, xy in any target ring. -/
theorem eval_two_quadratic_levels {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]
    (first second : List (List R)) (hfirst : first.length = 2) (hsecond : second.length = 2)
    (f : RingMap R S) (x : Nat → S) (a b c d : R) :
    (Tower.step (.step .base first) second).eval f x [a, b, c, d] =
      f.toFun a + f.toFun b * x 0 + (f.toFun c + f.toFun d * x 0) * x 1 := by
  simp only [Tower.eval, Tower.width, Tower.depth, hfirst, hsecond]
  change TowerLaws.evalFrom (x 1) 0
    [TowerLaws.evalFrom (x 0) 0 [f.toFun a, f.toFun b],
      TowerLaws.evalFrom (x 0) 0 [f.toFun c, f.toFun d]] = _
  simp only [TowerLaws.evalFrom]
  grind

/-! ## The QM31 descriptor and the square of its second generator -/

private def qm31Descriptor : List (Nat × List (Fin 2147483647)) :=
  [(2, [2147483646, 0]), (2, [2, 1, 0, 0])]

def qm31Tower : Tower (Fin 2147483647) :=
  .step (.step .base [[2147483646], [0]]) [[2, 1], [0, 0]]

theorem qm31_fromFlat : Tower.fromFlat qm31Descriptor = some qm31Tower := rfl

example : (Tower.fromFlat qm31Descriptor).map Tower.width = some 4 := by decide

example :
    (Tower.fromFlat qm31Descriptor).bind (fun t => match t with
      | .base => none
      | .step _ coeffs => (sparse coeffs).head?) = some (0, [2, 1]) := by decide

example :
    (Tower.fromFlat (R := Fin 2147483647) [(2, [2147483646, 0]), (2, [2, 1, 0])]).isNone := by decide

example : (Tower.fromFlat (R := Fin 2147483647) [(1, [0])]).isNone := by decide

/-- The decoded QM31 descriptor specifies these two equations in a target ring. -/
theorem qm31_realizes_iff {S : Type} [Lean.Grind.CommRing S]
    (f : RingMap (Fin 2147483647) S) (x : Nat → S) :
    qm31Tower.Realizes f x ↔ (x 0) ^ 2 = -1 ∧ (x 1) ^ 2 = 2 + x 0 := by
  have mapMinusOne : f.toFun 2147483646 = (-1 : S) := by
    calc
      f.toFun 2147483646 = f.toFun (-1) := congrArg f.toFun (by decide)
      _ = -1 := by rw [f.map_neg, f.map_one]
  have mapTwo : f.toFun 2 = (2 : S) := by
    calc
      f.toFun 2 = f.toFun (1 + 1) := congrArg f.toFun (by decide)
      _ = f.toFun 1 + f.toFun 1 := f.map_add 1 1
      _ = 2 := by rw [f.map_one]; grind
  change
    (True ∧ (x 0) ^ 2 = TowerLaws.evalFrom (x 0) 0 [f.toFun 2147483646, f.toFun 0]) ∧
      (x 1) ^ 2 = TowerLaws.evalFrom (x 1) 0
        [TowerLaws.evalFrom (x 0) 0 [f.toFun 2, f.toFun 1],
          TowerLaws.evalFrom (x 0) 0 [f.toFun 0, f.toFun 0]] ↔ _
  simp only [TowerLaws.evalFrom, mapMinusOne, mapTwo, f.map_zero, f.map_one, true_and]
  grind

private theorem qm31_valid : qm31Tower.Valid := by
  simp [qm31Tower, Tower.Valid, Tower.width]

-- The third basis vector represents the second generator u, so u² = 2 + i.
example :
    (qm31Tower.multiply qm31_valid ⟨[0, 0, 1, 0], rfl⟩ ⟨[0, 0, 1, 0], rfl⟩).val =
      [2, 1, 0, 0] := by decide

end TowerSpec

#print axioms TowerSpec.fin9_realizes
#print axioms TowerSpec.eval_two_quadratic_levels
#print axioms TowerSpec.qm31_realizes_iff
