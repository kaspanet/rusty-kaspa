import TowerLaws

namespace TowerSpec

universe u

private def reduceStep {A : Type u} (z : A) (add mul : A → A → A)
    (r : List A) (offset : Nat) (xs : List A) : List A :=
  let high := xs.getLastD z
  let lower := xs.dropLast
  lower.take offset ++ List.zipWith (fun a ri => add a (mul ri high)) (lower.drop offset) r

/-- Remove the highest coefficient at each step, adding its shifted multiple of the
reduction coefficients to the remaining low-first coefficients. -/
def reduceHigh {A : Type u} (z : A) (add mul : A → A → A) (r : List A) :
    (steps : Nat) → (xs : List A) → List A
  | 0, xs => xs
  | steps + 1, xs => reduceHigh z add mul r steps (reduceStep z add mul r steps xs)

/-- The leading coefficient removed at each step is the quotient coefficient at
that step's offset. Appending each removed coefficient after the lower offsets
have been processed produces the quotient in low-first order. -/
def quotientHigh {A : Type u} (z : A) (add mul : A → A → A) (r : List A) :
    (steps : Nat) → (xs : List A) → List A
  | 0, _ => []
  | steps + 1, xs =>
    quotientHigh z add mul r steps (reduceStep z add mul r steps xs) ++ [xs.getLastD z]

theorem quotientHigh_length {A : Type u} (z : A) (add mul : A → A → A)
    (r : List A) (steps : Nat) (xs : List A) :
    (quotientHigh z add mul r steps xs).length = steps := by
  induction steps generalizing xs with
  | zero => rfl
  | succ steps ih => simp [quotientHigh, ih]

private theorem step_shape {A : Type u} {r xs : List A} {offset : Nat}
    (hk : 2 ≤ r.length) (hx : xs.length = r.length + (offset + 1)) :
    xs ≠ [] ∧ xs.dropLast.length = r.length + offset ∧
      (xs.dropLast.take offset).length = offset ∧ (xs.dropLast.drop offset).length = r.length := by
  have nonempty : xs ≠ [] := by
    intro hempty
    have hzero : xs.length = 0 := congrArg List.length hempty
    omega
  have lowerLength : xs.dropLast.length = r.length + offset := by
    rw [List.length_dropLast, hx]
    omega
  refine ⟨nonempty, lowerLength, List.length_take_of_le (by omega), ?_⟩
  rw [List.length_drop, lowerLength]
  omega

private theorem reduceStep_length {A : Type u} (z : A) (add mul : A → A → A)
    {r xs : List A} {offset : Nat}
    (hk : 2 ≤ r.length) (hx : xs.length = r.length + (offset + 1)) :
    (reduceStep z add mul r offset xs).length = r.length + offset := by
  obtain ⟨_, _, takeLength, dropLength⟩ := step_shape hk hx
  simp [reduceStep, takeLength, dropLength, Nat.add_comm]

theorem reduceHigh_length {A : Type u} (z : A) (add mul : A → A → A)
    (r : List A) (steps : Nat) (xs : List A) (hk : 2 ≤ r.length)
    (hx : xs.length = r.length + steps) : (reduceHigh z add mul r steps xs).length = r.length := by
  induction steps generalizing xs with
  | zero => simpa only [reduceHigh, Nat.add_zero] using hx
  | succ steps ih =>
    exact ih _ (reduceStep_length z add mul hk hx)

private theorem append_high {A : Type u} (z : A) {xs : List A} (h : xs ≠ []) :
    xs.dropLast ++ [xs.getLastD z] = xs := by
  cases xs with
  | nil => contradiction
  | cons a xs =>
    rw [List.getLastD_cons, ← List.getLast_eq_getLastD h]
    exact List.dropLast_concat_getLast h

section Evaluation

variable {A S : Type u} [Lean.Grind.CommRing S]

private theorem evalAppend (X : S) (offset : Nat) (xs ys : List S) :
    TowerLaws.evalFrom X offset (xs ++ ys) =
      TowerLaws.evalFrom X offset xs + TowerLaws.evalFrom X (offset + xs.length) ys := by
  induction xs generalizing offset with
  | nil =>
    simp only [List.nil_append, List.length_nil, Nat.add_zero, TowerLaws.evalFrom]
    grind
  | cons a xs ih =>
    simp only [List.cons_append, TowerLaws.evalFrom, List.length_cons, ih]
    rw [show offset + 1 + xs.length = offset + (xs.length + 1) by omega]
    grind

private theorem evalAppendSingleton (X : S) (xs : List S) (last : S) :
    TowerLaws.evalFrom X 0 (xs ++ [last]) =
      TowerLaws.evalFrom X 0 xs + last * X ^ xs.length := by
  rw [evalAppend]
  simp only [TowerLaws.evalFrom, Nat.zero_add]
  grind

private theorem evalZipAddScaled (add mul : A → A → A) (f : A → S) (X : S)
    (ha : ∀ a b, f (add a b) = f a + f b) (hm : ∀ a b, f (mul a b) = f a * f b)
    (high : A) (offset : Nat) (acc r : List A) (h : acc.length = r.length) :
    TowerLaws.evalFrom X offset ((List.zipWith (fun a ri => add a (mul ri high)) acc r).map f) =
      TowerLaws.evalFrom X offset (acc.map f) +
      TowerLaws.evalFrom X offset ((r.map f).map (fun ri => ri * f high)) := by
  induction acc generalizing offset r with
  | nil =>
    cases r with
    | nil => simp [TowerLaws.evalFrom, Lean.Grind.Semiring.add_zero]
    | cons => simp at h
  | cons a acc ih =>
    cases r with
    | nil => simp at h
    | cons ri r =>
      have htail : acc.length = r.length := Nat.succ.inj h
      simp only [List.zipWith_cons_cons, List.map_cons, TowerLaws.evalFrom, ha, hm]
      rw [ih _ _ htail]
      grind

private theorem reduceStep_modulus (z : A) (add mul : A → A → A) (f : A → S) (X : S)
    (ha : ∀ a b, f (add a b) = f a + f b) (hm : ∀ a b, f (mul a b) = f a * f b)
    {r xs : List A} {offset : Nat}
    (hk : 2 ≤ r.length) (hx : xs.length = r.length + (offset + 1)) :
    TowerLaws.evalFrom X 0 (xs.map f) =
      TowerLaws.evalFrom X 0 ((reduceStep z add mul r offset xs).map f) +
        (f (xs.getLastD z) * X ^ offset) * (X ^ r.length - TowerLaws.evalFrom X 0 (r.map f)) := by
  obtain ⟨nonempty, lowerLength, takeLength, dropLength⟩ := step_shape hk hx
  have original :
      TowerLaws.evalFrom X 0 (xs.map f) =
        TowerLaws.evalFrom X 0 (xs.dropLast.map f) + f (xs.getLastD z) * X ^ (r.length + offset) := by
    conv =>
      lhs
      rw [← append_high z nonempty]
    rw [List.map_append, List.map_cons, List.map_nil, evalAppendSingleton, List.length_map, lowerLength]
  have lower :
      TowerLaws.evalFrom X 0 (xs.dropLast.map f) =
        TowerLaws.evalFrom X 0 ((xs.dropLast.take offset).map f) +
          TowerLaws.evalFrom X offset ((xs.dropLast.drop offset).map f) := by
    conv =>
      lhs
      rw [← List.take_append_drop offset xs.dropLast]
    rw [List.map_append, evalAppend]
    simp only [List.length_map, Nat.zero_add, takeLength]
  have reduced :
      TowerLaws.evalFrom X 0 ((reduceStep z add mul r offset xs).map f) =
        TowerLaws.evalFrom X 0 (xs.dropLast.map f) +
          TowerLaws.evalFrom X offset ((r.map f).map (fun ri => ri * f (xs.getLastD z))) := by
    rw [reduceStep, List.map_append, evalAppend]
    simp only [List.length_map, Nat.zero_add, takeLength]
    rw [evalZipAddScaled add mul f X ha hm _ _ _ _ dropLength, lower]
    grind
  rw [original, reduced]
  have hkOffset : r.length ≤ r.length + offset := by omega
  have shift : r.length + offset - r.length = offset := by omega
  simpa only [shift] using TowerLaws.descendingReduction X (f (xs.getLastD z))
    (TowerLaws.evalFrom X 0 (xs.dropLast.map f)) (r.map f) (r.length + offset) r.length hkOffset

/-- At an arbitrary point the original evaluation equals the remainder evaluation
plus the quotient evaluation times the monic modulus at that point. -/
theorem reduceHigh_modulus (z : A) (add mul : A → A → A) (f : A → S) (X : S)
    (ha : ∀ a b, f (add a b) = f a + f b) (hm : ∀ a b, f (mul a b) = f a * f b)
    (r : List A) (steps : Nat) (xs : List A) (hk : 2 ≤ r.length)
    (hx : xs.length = r.length + steps) :
    TowerLaws.evalFrom X 0 (xs.map f) =
      TowerLaws.evalFrom X 0 ((reduceHigh z add mul r steps xs).map f) +
        TowerLaws.evalFrom X 0 ((quotientHigh z add mul r steps xs).map f) *
          (X ^ r.length - TowerLaws.evalFrom X 0 (r.map f)) := by
  induction steps generalizing xs with
  | zero =>
    simp only [reduceHigh, quotientHigh, List.map_nil, TowerLaws.evalFrom]
    grind
  | succ steps ih =>
    have hrest := ih _ (reduceStep_length z add mul hk hx)
    simp only [reduceHigh, quotientHigh, List.map_append, List.map_cons, List.map_nil,
      evalAppendSingleton, List.length_map, quotientHigh_length]
    rw [reduceStep_modulus z add mul f X ha hm hk hx, hrest]
    grind

theorem reduceHigh_eval {A S : Type u} [Lean.Grind.CommRing S]
    (z : A) (add mul : A → A → A) (f : A → S) (X : S)
    (hz : f z = 0) (ha : ∀ a b, f (add a b) = f a + f b)
    (hm : ∀ a b, f (mul a b) = f a * f b)
    (r : List A) (steps : Nat) (xs : List A) (hk : 2 ≤ r.length)
    (hx : xs.length = r.length + steps)
    (root : X ^ r.length = TowerLaws.evalFrom X 0 (r.map f)) :
    TowerLaws.evalFrom X 0 ((reduceHigh z add mul r steps xs).map f) =
      TowerLaws.evalFrom X 0 (xs.map f) := by
  have hf := reduceHigh_modulus z add mul f X ha hm r steps xs hk hx
  have zeroModulus : X ^ r.length - TowerLaws.evalFrom X 0 (r.map f) = f z := by
    rw [root, hz]
    grind
  rw [zeroModulus, hz] at hf
  grind

end Evaluation

end TowerSpec

#print axioms TowerSpec.reduceHigh_length
#print axioms TowerSpec.quotientHigh_length
#print axioms TowerSpec.reduceHigh_modulus
#print axioms TowerSpec.reduceHigh_eval
