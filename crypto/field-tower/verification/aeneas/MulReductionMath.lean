import MulEvaluation
import MulSparseMath

namespace FieldTowerVerification

universe u
variable {R S : Type u} [Lean.Grind.CommRing S]

theorem reduceTerms_length [Add R] (product : List R → List R → List R) (width shift : Nat)
    (high : List R) (terms : List (Nat × List R)) (low : List R) :
    (reduceTerms product width shift high terms low).length = low.length := by
  induction terms generalizing low with
  | nil => rfl
  | cons term terms ih =>
    obtain ⟨i, coefficient⟩ := term
    rw [reduceTerms, ih, addCoefficientBlock_length]

private theorem reduceTerms_eval [Add R] (product : List R → List R → List R)
    (width degree shift : Nat) (f : List R → S) (X : S)
    (hadd : ∀ a b, a.length = width → b.length = width → f (List.zipWith (· + ·) a b) = f a + f b)
    (hmul : ∀ a b, a.length = width → b.length = width → f (product a b) = f a * f b)
    (productWidth : ∀ a b, (product a b).length = width)
    (high low : List R) (terms : List (Nat × List R))
    (highWidth : high.length = width) (lowWidth : low.length = (degree + shift) * width)
    (termShape : ∀ term ∈ terms, term.1 < degree ∧ term.2.length = width) :
    blockEval width f X (reduceTerms product width shift high terms low) 0 (degree + shift) =
      blockEval width f X low 0 (degree + shift) + f high * evalSparse X f shift terms := by
  induction terms generalizing low with
  | nil => simp [reduceTerms, evalSparse, Lean.Grind.Semiring.mul_zero, Lean.Grind.Semiring.add_zero]
  | cons term terms ih =>
    obtain ⟨i, coefficient⟩ := term
    obtain ⟨hi, hc⟩ := termShape (i, coefficient) (List.mem_cons_self ..)
    have tailShape : ∀ term ∈ terms, term.1 < degree ∧ term.2.length = width :=
      fun term hterm => termShape term (List.mem_cons_of_mem _ hterm)
    have indexFits : (shift + i + 1) * width ≤ low.length := by
      rw [lowWidth]
      exact Nat.mul_le_mul_right _ (by omega)
    have evalFits : (0 + (degree + shift)) * width ≤ low.length := by simp [lowWidth]
    rw [reduceTerms, ih _ (by rw [addCoefficientBlock_length, lowWidth]) tailShape,
      blockEval_add _ _ _ _ _ _ _ _ hadd (productWidth coefficient high) indexFits evalFits,
      ite_eq_left (by omega), hmul coefficient high hc highWidth, evalSparse]
    grind

private theorem evalSparse_shift (X : S) (f : List R → S) (shift : Nat) (terms : List (Nat × List R)) :
    evalSparse X f shift terms = X ^ shift * evalSparse X f 0 terms := by
  induction terms with
  | nil => simp [evalSparse, Lean.Grind.Semiring.mul_zero]
  | cons term terms ih =>
    obtain ⟨i, coefficient⟩ := term
    simp only [evalSparse, Nat.zero_add, Lean.Grind.Semiring.pow_add, ih]
    grind

/-- At a realization of the reduction relation, each descending iteration
preserves the evaluation of the live prefix after discarding one high term. -/
theorem reduceBlocks_eval [Add R] (product : List R → List R → List R)
    (width degree : Nat) (terms : List (Nat × List R)) (f : List R → S) (X : S)
    (hadd : ∀ a b, a.length = width → b.length = width → f (List.zipWith (· + ·) a b) = f a + f b)
    (hmul : ∀ a b, a.length = width → b.length = width → f (product a b) = f a * f b)
    (productWidth : ∀ a b, (product a b).length = width)
    (termShape : ∀ term ∈ terms, term.1 < degree ∧ term.2.length = width)
    (root : X ^ degree = evalSparse X f 0 terms) (remaining : Nat) (polynomial : List R)
    (liveWidth : (degree + remaining) * width ≤ polynomial.length) :
    blockEval width f X (reduceBlocks product degree width terms remaining polynomial) 0 degree =
      blockEval width f X polynomial 0 (degree + remaining) := by
  induction remaining generalizing polynomial with
  | zero => rfl
  | succ remaining ih =>
    let m := degree + remaining
    let boundary := m * width
    let low := polynomial.take boundary
    let high := polynomial.drop boundary
    let coefficient := high.take width
    let reduced := reduceTerms product width remaining coefficient terms low
    have live : (m + 1) * width ≤ polynomial.length := by
      simpa only [m, Nat.add_assoc] using liveWidth
    have below : boundary ≤ polynomial.length :=
      (Nat.mul_le_mul_right _ (Nat.le_succ m)).trans live
    have lowLen : low.length = boundary := List.length_take_of_le below
    have highMin : width ≤ high.length := by
      rw [Nat.add_mul, Nat.one_mul] at live
      simp only [high, List.length_drop, boundary]
      omega
    have coeffLen : coefficient.length = width := List.length_take_of_le highMin
    have reducedLen : reduced.length = boundary :=
      (reduceTerms_length product width remaining coefficient terms low).trans lowLen
    have recursiveFits : (degree + remaining) * width ≤ (reduced ++ high).length := by
      simp [List.length_append, reducedLen, boundary, m]
    change blockEval width f X (reduceBlocks product degree width terms remaining (reduced ++ high)) 0 degree = _
    rw [ih _ recursiveFits]
    have sameWidth : (0 + m) * width ≤ boundary := by simp [boundary]
    calc
      blockEval width f X (reduced ++ high) 0 m = blockEval width f X reduced 0 m := by
        rw [← blockEval_take width f X (reduced ++ high) 0 m boundary sameWidth, List.take_left' reducedLen]
      _ = blockEval width f X low 0 m + f coefficient * evalSparse X f remaining terms :=
        reduceTerms_eval product width degree remaining f X hadd hmul productWidth coefficient low terms
          coeffLen lowLen termShape
      _ = blockEval width f X polynomial 0 m + f coefficient * X ^ m := by
        rw [blockEval_take width f X polynomial 0 m boundary sameWidth, evalSparse_shift, ← root,
          show m = remaining + degree by omega, Lean.Grind.Semiring.pow_add]
      _ = blockEval width f X polynomial 0 (degree + (remaining + 1)) := by
        rw [show degree + (remaining + 1) = m + 1 by omega, blockEval_split width f X polynomial 0 m 1]
        simp only [Nat.zero_add, blockEval, coefficientBlock_take_drop, Lean.Grind.Semiring.add_zero]
        rfl

theorem reduceBlocks_length [Add R] (product : List R → List R → List R) (width degree : Nat)
    (terms : List (Nat × List R)) (remaining : Nat) (polynomial : List R) :
    (reduceBlocks product degree width terms remaining polynomial).length = polynomial.length := by
  induction remaining generalizing polynomial with
  | zero => rfl
  | succ remaining ih =>
    rw [reduceBlocks, ih, List.length_append, reduceTerms_length, ← List.length_append, List.take_append_drop]

end FieldTowerVerification
