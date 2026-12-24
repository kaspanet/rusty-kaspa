import Lean

/-!
# What a tower and its coefficients mean

The coefficient ring is R. Each layer adds one generator with a prescribed
power. For example, the rule X² = 2 has coefficients [[2], [0]] and a value [a, b]
represents a + bX. All coefficients here have already been decoded.
-/

universe u

namespace TowerSpec

/-- Each step introduces one generator X. With k coefficients, the relation is
`X^k = r₀ + r₁ X + … + rₖ₋₁ X^(k-1)`. `coeffs[i]` represents rᵢ in the lower tower. -/
inductive Tower (R : Type u) where
  | base
  | step (lower : Tower R) (coeffs : List (List R))

namespace Tower

variable {R : Type u}

/-- Number of base coefficients in one element. Each coefficient occupies
a full lower-level block, including zero coefficients. -/
def width (t : Tower R) : Nat :=
  match t with
  | .base => 1
  | .step lower coeffs => coeffs.length * lower.width

def depth (t : Tower R) : Nat :=
  match t with
  | .base => 0
  | .step lower _coeffs => lower.depth + 1

/-- Structural conditions on a decoded tower. The degree fits in one byte
and each coefficient has the expected width. The relation may be reducible. -/
def Valid (t : Tower R) : Prop :=
  match t with
  | .base => True
  | .step lower coeffs =>
      lower.Valid ∧ 2 ≤ coeffs.length ∧ coeffs.length ≤ 255 ∧
        ∀ c ∈ coeffs, c.length = lower.width

/-- A full-width coefficient vector at a tower level. -/
abbrev Element (t : Tower R) := { xs : List R // xs.length = t.width }

/-- The decoded descriptor lists layers from the base outwards.
Each pair records the degree and all coefficients in increasing order of powers. -/
def toFlat (t : Tower R) : List (Nat × List R) :=
  match t with
  | .base => []
  | .step lower coeffs => lower.toFlat ++ [(coeffs.length, coeffs.flatten)]

end Tower

variable {R : Type u}

/-- Split the flat list into coefficient blocks, lowest power first.
Short inputs produce short or empty blocks. Extra entries after the last block are ignored. -/
def blocks (width count : Nat) (xs : List R) : List (List R) :=
  match count with
  | 0 => []
  | n + 1 => xs.take width :: blocks width n (xs.drop width)

end TowerSpec

namespace TowerLaws

variable {R : Type u} [ringR : Lean.Grind.CommRing R]

/-- Evaluate coefficients in increasing powers, starting at the specified exponent. -/
def evalFrom (X : R) (i : Nat) (coeffs : List R) : R :=
  match coeffs with
  | [] => 0
  | rᵢ :: rest => rᵢ * X ^ i + evalFrom X (i + 1) rest

end TowerLaws

namespace TowerSpec

/-- A map of coefficient rings that preserves the indicated ring operations. -/
structure RingMap (R S : Type u) [ringR : Lean.Grind.CommRing R] [ringS : Lean.Grind.CommRing S] where
  toFun (coeff : R) : S
  map_zero : toFun 0 = 0
  map_one : toFun 1 = 1
  map_add : ∀ a b, toFun (a + b) = toFun a + toFun b
  map_mul : ∀ a b, toFun (a * b) = toFun a * toFun b
  map_neg : ∀ a, toFun (-a) = -toFun a

namespace Tower

variable {R S : Type u} [ringR : Lean.Grind.CommRing R] [ringS : Lean.Grind.CommRing S]

/-- Interpret a list by ordinary polynomial evaluation in the target ring.
For two quadratic levels, `[a,b,c,d]` splits into `[a,b]` and `[c,d]`.
The two blocks are evaluated at `x 0`, then combined as A + B · (x 1).
This function accepts raw lists. Callers must check width separately. -/
def eval (t : Tower R) (f : RingMap R S) (x : (index : Nat) → S) (xs : List R) : S :=
  match t with
  | .base => f.toFun (xs.headD 0)
  | .step lower coeffs =>
    TowerLaws.evalFrom (x lower.depth) 0
      ((blocks lower.width coeffs.length xs).map (fun block => lower.eval f x block))

/-- Check the defining equations at the chosen generator values.
At a step, `x lower.depth` is the new generator. Each coefficient on the right
is a polynomial in the earlier generators, evaluated in the lower tower. -/
def Realizes (t : Tower R) (f : RingMap R S) (x : (index : Nat) → S) : Prop :=
  match t with
  | .base => True
  | .step lower coeffs =>
    lower.Realizes f x ∧
      (x lower.depth) ^ coeffs.length =
        TowerLaws.evalFrom (x lower.depth) 0 (coeffs.map (fun c => lower.eval f x c))

end Tower

/-! ## Which expressions must the coefficient lists represent?

An expression can use the coefficients and any generator in the tower,
with no degree bound. Its value is given by ordinary ring operations.
-/

/-- Polynomial expressions whose generators are bounded by the tower depth. -/
inductive Term (R : Type u) (depth : Nat) where
  | const (value : R)
  | gen (index : Fin depth)
  | add (left right : Term R depth)
  | mul (left right : Term R depth)
  | neg (term : Term R depth)

variable {R S : Type u} [ringR : Lean.Grind.CommRing R] [ringS : Lean.Grind.CommRing S]

def Term.eval {depth : Nat} (f : RingMap R S) (x : (index : Nat) → S) (term : Term R depth) : S :=
  match term with
  | .const value => f.toFun value
  | .gen index => x index.val
  | .add left right => left.eval f x + right.eval f x
  | .mul left right => left.eval f x * right.eval f x
  | .neg operand => -(operand.eval f x)

end TowerSpec
