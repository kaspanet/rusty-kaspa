import TowerLaws

namespace TowerSpec

universe u

variable {A S : Type u}

/-- Add overlapping coefficients and keep the remainder of the longer list. -/
private def addCoefficients (add : A → A → A) : List A → List A → List A
  | [], ys => ys
  | x :: xs, [] => x :: xs
  | x :: xs, y :: ys => add x y :: addCoefficients add xs ys

/-- Multiplication by the indeterminate shifts the low-first coefficients. -/
private def shiftCoefficients (z : A) : List A → List A
  | [] => []
  | x :: xs => z :: x :: xs

/-- Accumulate the partial products of two low-first coefficient lists. -/
def convolution (z : A) (add mul : A → A → A) : List A → List A → List A
  | [], _ => []
  | x :: xs, ys =>
    addCoefficients add (ys.map (mul x)) (shiftCoefficients z (convolution z add mul xs ys))

private theorem addCoefficients_length (add : A → A → A) (xs ys : List A) :
    (addCoefficients add xs ys).length = max xs.length ys.length := by
  induction xs generalizing ys with
  | nil => simp [addCoefficients]
  | cons x xs ih =>
    cases ys with
    | nil => simp [addCoefficients]
    | cons y ys => simp only [addCoefficients, List.length_cons, ih, Nat.succ_max_succ]

private theorem shiftCoefficients_length (z : A) (xs : List A) (h : 0 < xs.length) :
    (shiftCoefficients z xs).length = xs.length + 1 := by
  cases xs with
  | nil => simp at h
  | cons x xs => rfl

private theorem convolution_cons_length (z : A) (add mul : A → A → A)
    (x : A) (xs ys : List A) (hy : 0 < ys.length) :
    (convolution z add mul (x :: xs) ys).length = ys.length + xs.length := by
  induction xs generalizing x with
  | nil => simp [convolution, addCoefficients_length, shiftCoefficients]
  | cons y xs ih =>
    have nonempty : 0 < (convolution z add mul (y :: xs) ys).length := by
      rw [ih]
      omega
    rw [convolution, addCoefficients_length, List.length_map, shiftCoefficients_length _ _ nonempty,
      ih, List.length_cons]
    omega

theorem convolution_length {A : Type u} (z : A) (add mul : A → A → A) (xs ys : List A)
    {k : Nat} (hk : 2 ≤ k) (hx : xs.length = k) (hy : ys.length = k) :
    (convolution z add mul xs ys).length = k + (k - 1) := by
  cases xs with
  | nil => simp at hx; omega
  | cons x xs =>
    rw [convolution_cons_length z add mul x xs ys (by omega), hy]
    simp only [List.length_cons] at hx
    omega

section Evaluation

variable [Lean.Grind.CommRing S]

open Lean.Grind.Semiring (add_zero mul_zero zero_mul mul_one pow_zero pow_succ)

private theorem coeff_addCoefficients (add : A → A → A) (f : A → S)
    (ha : ∀ a b, f (add a b) = f a + f b) (xs ys : List A) (i : Nat) :
    TowerLaws.coeff ((addCoefficients add xs ys).map f) i =
      TowerLaws.coeff (xs.map f) i + TowerLaws.coeff (ys.map f) i := by
  induction xs generalizing ys i with
  | nil => simp [addCoefficients, TowerLaws.coeff, Lean.Grind.AddCommMonoid.zero_add]
  | cons x xs ih =>
    cases ys with
    | nil => simp [addCoefficients, TowerLaws.coeff, add_zero]
    | cons y ys =>
      cases i with
      | zero => simp [addCoefficients, TowerLaws.coeff, ha]
      | succ i => simpa [addCoefficients, TowerLaws.coeff] using ih ys i

private theorem coeff_scale (mul : A → A → A) (f : A → S)
    (hm : ∀ a b, f (mul a b) = f a * f b) (x : A) (ys : List A) (i : Nat) :
    TowerLaws.coeff ((ys.map (mul x)).map f) i = f x * TowerLaws.coeff (ys.map f) i := by
  simp only [TowerLaws.coeff, List.map_map, List.getElem?_map]
  cases ys[i]? <;> simp [Function.comp_def, hm, mul_zero]

private theorem coeff_shift_zero (z : A) (f : A → S) (hz : f z = 0) (xs : List A) :
    TowerLaws.coeff ((shiftCoefficients z xs).map f) 0 = 0 := by
  cases xs <;> simp [shiftCoefficients, TowerLaws.coeff, hz]

private theorem coeff_shift_succ (z : A) (f : A → S) (xs : List A) (i : Nat) :
    TowerLaws.coeff ((shiftCoefficients z xs).map f) (i + 1) = TowerLaws.coeff (xs.map f) i := by
  cases xs <;> simp [shiftCoefficients, TowerLaws.coeff]

/-- The coefficient at index `i` agrees with the low-first convolution sum. -/
theorem convolution_coeff (z : A) (add mul : A → A → A) (f : A → S)
    (hz : f z = 0) (ha : ∀ a b, f (add a b) = f a + f b) (hm : ∀ a b, f (mul a b) = f a * f b)
    (xs ys : List A) (i : Nat) :
    TowerLaws.coeff ((convolution z add mul xs ys).map f) i =
      TowerLaws.productCoeff (xs.map f) (ys.map f) i := by
  induction xs generalizing i with
  | nil => simp [convolution, TowerLaws.coeff, TowerLaws.productCoeff]
  | cons x xs ih =>
    rw [convolution, coeff_addCoefficients add f ha, coeff_scale mul f hm]
    cases i with
    | zero => simp only [coeff_shift_zero z f hz, add_zero, List.map_cons, TowerLaws.productCoeff]
    | succ i => simp only [coeff_shift_succ, ih, List.map_cons, TowerLaws.productCoeff]

private theorem eval_addCoefficients (add : A → A → A) (f : A → S) (X : S)
    (ha : ∀ a b, f (add a b) = f a + f b) (xs ys : List A) (i : Nat) :
    TowerLaws.evalFrom X i ((addCoefficients add xs ys).map f) =
      TowerLaws.evalFrom X i (xs.map f) + TowerLaws.evalFrom X i (ys.map f) := by
  induction xs generalizing ys i with
  | nil => simp [addCoefficients, TowerLaws.evalFrom, Lean.Grind.AddCommMonoid.zero_add]
  | cons x xs ih =>
    cases ys with
    | nil => simp [addCoefficients, TowerLaws.evalFrom, add_zero]
    | cons y ys =>
      simp only [addCoefficients, List.map_cons, TowerLaws.evalFrom, ih, ha]
      grind

private theorem eval_scale (mul : A → A → A) (f : A → S) (X : S)
    (hm : ∀ a b, f (mul a b) = f a * f b) (x : A) (ys : List A) (i : Nat) :
    TowerLaws.evalFrom X i ((ys.map (mul x)).map f) =
      f x * TowerLaws.evalFrom X i (ys.map f) := by
  induction ys generalizing i with
  | nil => simp [TowerLaws.evalFrom, mul_zero]
  | cons y ys ih =>
    simp only [List.map_cons, TowerLaws.evalFrom, ih, hm]
    grind

private theorem evalFrom_succ (X : S) (i : Nat) (xs : List S) :
    TowerLaws.evalFrom X (i + 1) xs = X * TowerLaws.evalFrom X i xs := by
  induction xs generalizing i with
  | nil => simp [TowerLaws.evalFrom, mul_zero]
  | cons x xs ih =>
    simp only [TowerLaws.evalFrom, ih, pow_succ]
    grind

private theorem eval_cons (X x : S) (xs : List S) :
    TowerLaws.evalFrom X 0 (x :: xs) = x + X * TowerLaws.evalFrom X 0 xs := by
  rw [TowerLaws.evalFrom, pow_zero, mul_one, evalFrom_succ]

private theorem eval_shift (z : A) (f : A → S) (X : S) (hz : f z = 0) (xs : List A) :
    TowerLaws.evalFrom X 0 ((shiftCoefficients z xs).map f) =
      X * TowerLaws.evalFrom X 0 (xs.map f) := by
  cases xs with
  | nil => simp [shiftCoefficients, TowerLaws.evalFrom, mul_zero]
  | cons x xs => simp only [shiftCoefficients, List.map_cons, eval_cons, hz,
      Lean.Grind.AddCommMonoid.zero_add]

set_option linter.unusedVariables false in
/-- Evaluation respects convolution. The length hypotheses match the interface of the reduction proof. -/
theorem convolution_eval {A S : Type u} [Lean.Grind.CommRing S]
    (z : A) (add mul : A → A → A) (f : A → S) (X : S) (hz : f z = 0)
    (ha : ∀ a b, f (add a b) = f a + f b) (hm : ∀ a b, f (mul a b) = f a * f b)
    (xs ys : List A) {k : Nat} (hk : 2 ≤ k) (hx : xs.length = k) (hy : ys.length = k) :
    TowerLaws.evalFrom X 0 ((convolution z add mul xs ys).map f) =
      TowerLaws.evalFrom X 0 (xs.map f) * TowerLaws.evalFrom X 0 (ys.map f) := by
  suffices eval_all : ∀ as : List A,
      TowerLaws.evalFrom X 0 ((convolution z add mul as ys).map f) =
        TowerLaws.evalFrom X 0 (as.map f) * TowerLaws.evalFrom X 0 (ys.map f) from eval_all xs
  intro as
  induction as with
  | nil => simp [convolution, TowerLaws.evalFrom, zero_mul]
  | cons a as ih =>
    rw [convolution, eval_addCoefficients add f X ha, eval_scale mul f X hm, eval_shift z f X hz,
      ih, List.map_cons, eval_cons]
    grind

end Evaluation

#print axioms convolution_length
#print axioms convolution_coeff
#print axioms convolution_eval

end TowerSpec
