/-
Mathematical laws for scalar multiplication, quadratic multiplication and one descending reduction step.
The ring operations here are abstract. The statements do not model Rust
decoding, indexing, scratch storage, or the representation of base elements.
-/
import Lean

namespace TowerLaws

universe u
variable {R : Type u} [Lean.Grind.CommRing R]

/-- Coefficients are stored from low to high. Missing coefficients are zero. -/
def coeff (p : List R) (i : Nat) : R :=
  p[i]?.getD 0

/-- Coefficient of the unreduced convolution product. -/
def productCoeff : List R → List R → Nat → R
  | [], _, _ => 0
  | a :: _, q, 0 => a * coeff q 0
  | a :: p, q, i + 1 => a * coeff q (i + 1) + productCoeff p q i

private theorem zeroCoeff (pad i : Nat) : coeff (List.replicate pad (0 : R)) i = 0 := by
  induction pad generalizing i with
  | zero => simp [coeff]
  | succ pad ih =>
    cases i with
    | zero => simp [List.replicate_succ, coeff]
    | succ i =>
      simpa [List.replicate_succ, coeff] using ih i

private theorem zeroProduct (pad : Nat) (q : List R) (i : Nat) :
    productCoeff (List.replicate pad 0) q i = 0 := by
  induction pad generalizing i with
  | zero => simp [productCoeff]
  | succ pad ih =>
    cases i <;> simp only [List.replicate_succ, productCoeff]
    · grind
    · rw [ih]
      grind

private theorem scaledCoeff (c : R) (q : List R) (i : Nat) :
    coeff (q.map (fun a => a * c)) i = coeff q i * c := by
  simp only [coeff, List.getElem?_map]
  cases q[i]? <;> simp <;> grind

/-- Multiplying by a scalar embedded on the left scales each coefficient. -/
theorem scalarLeft (c : R) (q : List R) (pad i : Nat) :
    productCoeff (c :: List.replicate pad 0) q i = coeff (q.map (fun a => a * c)) i := by
  rw [scaledCoeff]
  cases i <;> simp only [productCoeff, zeroProduct] <;> grind

/-- The same coefficient law holds when the embedded scalar is on the right. -/
theorem scalarRight (c : R) (p : List R) (pad i : Nat) :
    productCoeff p (c :: List.replicate pad 0) i = coeff (p.map (fun a => a * c)) i := by
  rw [scaledCoeff]
  induction p generalizing i with
  | nil => simp [productCoeff, coeff] <;> grind
  | cons a p ih =>
    cases i with
    | zero => simp [productCoeff, coeff]
    | succ i =>
      have h : coeff (c :: List.replicate pad 0) (i + 1) = 0 := zeroCoeff pad i
      change a * coeff (c :: List.replicate pad 0) (i + 1) +
        productCoeff p (c :: List.replicate pad 0) i = coeff p i * c
      rw [h, ih]
      grind

/-- Scalar multiplication cannot introduce any coefficient outside the input bound. -/
theorem scalarDegreeBound (c : R) (p : List R) (pad i : Nat) (h : p.length ≤ i) :
    productCoeff (c :: List.replicate pad 0) p i = 0 ∧
    productCoeff p (c :: List.replicate pad 0) i = 0 := by
  rw [scalarLeft, scalarRight]
  have outOfBounds : (p.map (fun a => a * c)).length ≤ i := by simpa using h
  simp [coeff, List.getElem?_eq_none outOfBounds]

/-- Add one reduction term when its coefficient is present. -/
def addReduction (low high : R) (r : Option R) : R :=
  match r with
  | none => low
  | some c => low + c * high

private theorem addReduction_eq (low high : R) (r : Option R) :
    addReduction low high r = low + r.getD 0 * high := by
  cases r <;> simp [addReduction] <;> grind

/-- The product differs from the direct linear remainder by an explicit
multiple of the monic modulus X² - r₀ - r₁X. An omitted term means zero. -/
theorem quadraticReduction (a₀ a₁ b₀ b₁ X : R) (r₀ r₁ : Option R) :
    (a₀ + a₁ * X) * (b₀ + b₁ * X) =
      addReduction (a₀ * b₀) (a₁ * b₁) r₀ +
      addReduction (a₀ * b₁ + a₁ * b₀) (a₁ * b₁) r₁ * X +
      (a₁ * b₁) * (X * X - r₀.getD 0 - r₁.getD 0 * X) := by
  simp only [addReduction_eq]
  grind

/-- In the quotient, the modulus term vanishes and only the linear update remains. -/
theorem quadraticAtRoot (a₀ a₁ b₀ b₁ X : R) (r₀ r₁ : Option R)
    (h : X * X = r₀.getD 0 + r₁.getD 0 * X) :
    (a₀ + a₁ * X) * (b₀ + b₁ * X) =
      addReduction (a₀ * b₀) (a₁ * b₁) r₀ +
      addReduction (a₀ * b₁ + a₁ * b₀) (a₁ * b₁) r₁ * X := by
  rw [quadraticReduction a₀ a₁ b₀ b₁ X r₀ r₁, h]
  grind

/-- The destination is below the current power and both natural-number offsets fit in 64 bits. -/
theorem reductionIndexBounds (m k i : Nat) (hi : i < k) (hk : k ≤ m) (hm : m < 2 ^ 64) :
    m - k + i < m ∧ m - k + i < 2 ^ 64 ∧ m - k < 2 ^ 64 := by
  have smaller : m - k + i < m := by omega
  exact ⟨smaller, Nat.lt_trans smaller hm, Nat.lt_of_le_of_lt (Nat.sub_le m k) hm⟩

/-- The weighted coefficient at a shifted destination is a shifted modulus term. -/
theorem reductionTermPower (X high rᵢ : R) (shift i : Nat) :
    (rᵢ * high) * X ^ (shift + i) = high * X ^ shift * (rᵢ * X ^ i) := by
  rw [Lean.Grind.Semiring.pow_add]
  grind

/-- Evaluate coefficients in increasing powers, starting at the specified exponent. -/
def evalFrom (X : R) (i : Nat) : List R → R
  | [] => 0
  | rᵢ :: rest => rᵢ * X ^ i + evalFrom X (i + 1) rest

private theorem evalFrom_shift (X high : R) (shift i : Nat) (r : List R) :
    evalFrom X (shift + i) (r.map (fun rᵢ => rᵢ * high)) =
      high * X ^ shift * evalFrom X i r := by
  induction r generalizing i with
  | nil =>
    simp only [List.map_nil, evalFrom]
    grind
  | cons a r ih =>
    simp only [List.map_cons, evalFrom]
    rw [show shift + i + 1 = shift + (i + 1) by omega, ih, reductionTermPower]
    grind

/-- Replacing the term at power m with the scaled coefficients of r changes the
polynomial by an explicit multiple of X^k - r(X). The accumulator represents
the terms that were already present at other powers. -/
theorem descendingReduction (X high accumulator : R) (r : List R) (m k : Nat) (hk : k ≤ m) :
    accumulator + high * X ^ m =
      accumulator + evalFrom X (m - k) (r.map (fun rᵢ => rᵢ * high)) +
      high * X ^ (m - k) * (X ^ k - evalFrom X 0 r) := by
  have power : X ^ m = X ^ (m - k) * X ^ k := by
    calc
      X ^ m = X ^ (m - k + k) := by rw [Nat.sub_add_cancel hk]
      _ = X ^ (m - k) * X ^ k := Lean.Grind.Semiring.pow_add X (m - k) k
  have shift : evalFrom X (m - k) (r.map (fun rᵢ => rᵢ * high)) =
      high * X ^ (m - k) * evalFrom X 0 r := by
    simpa only [Nat.add_zero] using evalFrom_shift X high (m - k) 0 r
  rw [power, shift]
  grind

end TowerLaws

#print axioms TowerLaws.scalarLeft
#print axioms TowerLaws.scalarRight
#print axioms TowerLaws.scalarDegreeBound
#print axioms TowerLaws.quadraticReduction
#print axioms TowerLaws.quadraticAtRoot
#print axioms TowerLaws.reductionIndexBounds
#print axioms TowerLaws.reductionTermPower
#print axioms TowerLaws.descendingReduction
