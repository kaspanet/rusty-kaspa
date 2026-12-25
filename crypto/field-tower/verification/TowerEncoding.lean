import TowerQuotient

namespace TowerSpec

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

namespace Term

private def power {depth : Nat} (X : Term R depth) : Nat → Term R depth
  | 0 => .const 1
  | n + 1 => .mul (power X n) X

private theorem eval_power {depth : Nat} (X : Term R depth) (n : Nat)
    (f : RingMap R S) (x : Nat → S) :
    (power X n).eval f x = (X.eval f x) ^ n := by
  induction n with
  | zero => rw [power, eval, f.map_one, Lean.Grind.Semiring.pow_zero]
  | succ n ih => rw [power, eval, ih, Lean.Grind.Semiring.pow_succ]

/-- Build the expression for a low-first list of terms starting at exponent `i`. -/
private def polynomial {depth : Nat} (X : Term R depth) (i : Nat) :
    List (Term R depth) → Term R depth
  | [] => .const 0
  | coefficient :: rest => .add (.mul coefficient (power X i)) (polynomial X (i + 1) rest)

private theorem eval_polynomial {depth : Nat} (X : Term R depth) (i : Nat)
    (coefficients : List (Term R depth)) (f : RingMap R S) (x : Nat → S) :
    (polynomial X i coefficients).eval f x =
      TowerLaws.evalFrom (X.eval f x) i (coefficients.map (Term.eval f x)) := by
  induction coefficients generalizing i with
  | nil => exact f.map_zero
  | cons coefficient rest ih =>
    rw [polynomial, eval, eval, eval_power, ih, List.map_cons, TowerLaws.evalFrom]

end Term

namespace Tower

/-- Encode a low-first coefficient vector using an ambient set of generators. -/
def toTerm (t : Tower R) {depth : Nat} (bound : t.depth ≤ depth) (xs : List R) :
    Term R depth :=
  match t with
  | .base => .const (xs.headD 0)
  | .step lower coeffs =>
    have generatorBound : lower.depth < depth := Nat.lt_of_succ_le bound
    Term.polynomial (.gen ⟨lower.depth, generatorBound⟩) 0
      ((blocks lower.width coeffs.length xs).map fun block =>
        lower.toTerm (Nat.le_of_lt generatorBound) block)

theorem eval_toTerm (t : Tower R) {depth : Nat} (bound : t.depth ≤ depth) (xs : List R)
    (f : RingMap R S) (x : Nat → S) :
    (t.toTerm bound xs).eval f x = t.eval f x xs := by
  induction t generalizing xs with
  | base => rfl
  | step lower coeffs ih =>
    rw [toTerm, Term.eval_polynomial, eval]
    simp only [Term.eval, List.map_map, Function.comp_def, ih]

/-- Interpret coefficients as a polynomial expression in the quotient.
This map produces an algebra element. Byte serialization belongs to Rust. -/
def encode (t : Tower R) (xs : List R) : t.Algebra :=
  Algebra.ofTerm (t.toTerm (Nat.le_refl _) xs)

theorem eval_encode (t : Tower R) (xs : List R)
    (f : RingMap R S) (x : Nat → S) (h : t.Realizes f x) :
    Algebra.eval f x h (t.encode xs) = t.eval f x xs := by
  rw [encode, Algebra.eval_ofTerm, eval_toTerm]

/-- Specify a candidate product independently of the multiplication algorithm.
All three lists must have full width, since evaluation can ignore extra entries.
`Algebra.mul` forms the product of the two polynomial expressions. -/
def CorrectProduct (t : Tower R) (lhs rhs result : List R) : Prop :=
  t.Valid ∧ lhs.length = t.width ∧ rhs.length = t.width ∧ result.length = t.width ∧
    t.encode result = Algebra.mul (t.encode lhs) (t.encode rhs)

theorem correctProduct_iff_eval (t : Tower R) (lhs rhs result : List R) :
    t.CorrectProduct lhs rhs result ↔
      t.Valid ∧ lhs.length = t.width ∧ rhs.length = t.width ∧ result.length = t.width ∧
        ∀ (T : Type u) [Lean.Grind.CommRing T] (f : RingMap R T) (x : Nat → T),
          t.Realizes f x → t.eval f x result = t.eval f x lhs * t.eval f x rhs := by
  constructor
  · rintro ⟨valid, lhsWidth, rhsWidth, resultWidth, equal⟩
    refine ⟨valid, lhsWidth, rhsWidth, resultWidth, ?_⟩
    intro T _ f x h
    simpa only [eval_encode, Algebra.eval_mul] using congrArg (Algebra.eval f x h) equal
  · rintro ⟨valid, lhsWidth, rhsWidth, resultWidth, equal⟩
    refine ⟨valid, lhsWidth, rhsWidth, resultWidth, Algebra.eq_of_eval_eq ?_⟩
    intro T _ f x h
    simpa only [eval_encode, Algebra.eval_mul] using equal T f x h

omit [Lean.Grind.CommRing R] in
private theorem prefixDepthLe {p t : Tower R} (h : p.IsPrefix t) : p.depth ≤ t.depth := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => exact Nat.le_succ_of_le ih

/-- Padding to a valid larger tower encodes the same expression as using its
ambient generators to encode the smaller tower's vector. -/
theorem IsPrefix.encode_pad {p t : Tower R} (h : p.IsPrefix t) (ht : t.Valid)
    {xs : List R} (hxs : xs.length = p.width) :
    t.encode (xs ++ List.replicate (t.width - p.width) 0) =
      Algebra.ofTerm (p.toTerm (prefixDepthLe h) xs) := by
  apply Algebra.eq_of_eval_eq
  intro T _ f x model
  rw [eval_encode, Algebra.eval_ofTerm, eval_toTerm, h.eval_pad ht f x hxs]

/-- The two layers of the Mod17 tower test. -/
def mod17Example : Tower (Fin 17) :=
  .step (.step .base [[3], [0]]) [[1, 1], [0, 0]]

/-- The square of the product of the two generators has these coefficients. -/
theorem mod17Example_correctProduct :
    mod17Example.CorrectProduct [0, 0, 0, 1] [0, 0, 0, 1] [3, 3, 0, 0] := by
  refine (correctProduct_iff_eval _ _ _ _).mpr ⟨?_, rfl, rfl, rfl, ?_⟩
  · simp [mod17Example, Valid, width]
  · intro T _ f x model
    have low := model.1.2
    have high := model.2
    simp [mod17Example, eval, depth, width, blocks, TowerLaws.evalFrom, f.map_zero, f.map_one,
      Lean.Grind.Semiring.pow_zero, Lean.Grind.Semiring.pow_succ,
      Lean.Grind.Semiring.mul_one, Lean.Grind.Semiring.one_mul,
      Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] at low high ⊢
    grind

#print axioms eval_toTerm
#print axioms eval_encode
#print axioms correctProduct_iff_eval
#print axioms IsPrefix.encode_pad
#print axioms mod17Example_correctProduct

end Tower
end TowerSpec
