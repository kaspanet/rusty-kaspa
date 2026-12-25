import MulEvaluation

namespace FieldTowerVerification

universe u v
variable {R : Type u} {S : Type v}

private theorem convolveRightCoeffs_length [Add R] (product : List R → List R → List R)
    (width leftIndex : Nat) (left right : List R) (remaining rightIndex : Nat) (polynomial : List R) :
    (convolveRightCoeffs product width leftIndex left right remaining rightIndex polynomial).length = polynomial.length := by
  induction remaining generalizing rightIndex polynomial with
  | zero => rfl
  | succ remaining ih => rw [convolveRightCoeffs, ih, addCoefficientBlock_length]

theorem convolveLeftCoeffs_length [Add R] (product : List R → List R → List R)
    (k width : Nat) (left right : List R) (remaining leftIndex : Nat) (polynomial : List R) :
    (convolveLeftCoeffs product k width left right remaining leftIndex polynomial).length = polynomial.length := by
  induction remaining generalizing leftIndex polynomial with
  | zero => rfl
  | succ remaining ih => rw [convolveLeftCoeffs, ih, convolveRightCoeffs_length]

variable [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

private theorem convolveRightCoeffs_eval (product : List R → List R → List R)
    (k width : Nat) (f : List R → S) (X : S)
    (hadd : ∀ a b, a.length = width → b.length = width → f (List.zipWith (· + ·) a b) = f a + f b)
    (hmul : ∀ a b, a.length = width → b.length = width → f (product a b) = f a * f b)
    (hwidth : ∀ a b, a.length = width → b.length = width → (product a b).length = width)
    (left right : List R) (hx : left.length = k * width) (hy : right.length = k * width)
    (leftIndex : Nat) (hi : leftIndex < k) (remaining rightIndex : Nat) (hj : rightIndex + remaining ≤ k)
    (polynomial : List R) (hs : polynomial.length = (2 * k - 1) * width) :
    blockEval width f X (convolveRightCoeffs product width leftIndex left right remaining rightIndex polynomial)
      0 (2 * k - 1) =
      blockEval width f X polynomial 0 (2 * k - 1) +
        f (coefficientBlock width leftIndex left) * X ^ leftIndex * blockEval width f X right rightIndex remaining := by
  induction remaining generalizing rightIndex polynomial with
  | zero =>
    simp only [convolveRightCoeffs, blockEval]
    grind
  | succ remaining ih =>
    let a := coefficientBlock width leftIndex left
    let b := coefficientBlock width rightIndex right
    have ha : a.length = width := coefficientBlock_length _ _ _ (by
      rw [hx]
      exact Nat.mul_le_mul_right _ (by omega))
    have hb : b.length = width := coefficientBlock_length _ _ _ (by
      rw [hy]
      exact Nat.mul_le_mul_right _ (by omega))
    have hdest : (leftIndex + rightIndex + 1) * width ≤ polynomial.length := by
      rw [hs]
      exact Nat.mul_le_mul_right _ (by omega)
    have heval : (0 + (2 * k - 1)) * width ≤ polynomial.length := by simp [hs]
    have hwithin : 0 ≤ leftIndex + rightIndex ∧ leftIndex + rightIndex < 0 + (2 * k - 1) := by omega
    have hstep := blockEval_add width f X polynomial (product a b) (leftIndex + rightIndex) 0 (2 * k - 1)
      hadd (hwidth a b ha hb) hdest heval
    rw [ite_eq_left hwithin, hmul a b ha hb, Lean.Grind.Semiring.pow_add] at hstep
    let next := addCoefficientBlock width (leftIndex + rightIndex) polynomial (product a b)
    have hnext : next.length = (2 * k - 1) * width := by
      rw [addCoefficientBlock_length, hs]
    rw [convolveRightCoeffs]
    change blockEval width f X
      (convolveRightCoeffs product width leftIndex left right remaining (rightIndex + 1) next) 0 (2 * k - 1) = _
    rw [ih (rightIndex + 1) (by omega) next hnext]
    rw [hstep, blockEval]
    change _ = blockEval width f X polynomial 0 (2 * k - 1) +
      f a * X ^ leftIndex * (f b * X ^ rightIndex + blockEval width f X right (rightIndex + 1) remaining)
    grind

theorem convolveLeftCoeffs_eval (product : List R → List R → List R)
    (k width : Nat) (f : List R → S) (X : S)
    (hadd : ∀ a b, a.length = width → b.length = width → f (List.zipWith (· + ·) a b) = f a + f b)
    (hmul : ∀ a b, a.length = width → b.length = width → f (product a b) = f a * f b)
    (hwidth : ∀ a b, a.length = width → b.length = width → (product a b).length = width)
    (left right : List R) (hx : left.length = k * width) (hy : right.length = k * width)
    (remaining leftIndex : Nat) (hi : leftIndex + remaining ≤ k)
    (polynomial : List R) (hs : polynomial.length = (2 * k - 1) * width) :
    blockEval width f X (convolveLeftCoeffs product k width left right remaining leftIndex polynomial) 0 (2 * k - 1) =
      blockEval width f X polynomial 0 (2 * k - 1) +
        blockEval width f X left leftIndex remaining * blockEval width f X right 0 k := by
  induction remaining generalizing leftIndex polynomial with
  | zero =>
    simp only [convolveLeftCoeffs, blockEval]
    grind
  | succ remaining ih =>
    let next := convolveRightCoeffs product width leftIndex left right k 0 polynomial
    have hnext : next.length = (2 * k - 1) * width := by
      rw [convolveRightCoeffs_length, hs]
    have hrightCoeffs := convolveRightCoeffs_eval product k width f X hadd hmul hwidth left right hx hy leftIndex (by omega)
      k 0 (by omega) polynomial hs
    rw [convolveLeftCoeffs]
    change blockEval width f X
      (convolveLeftCoeffs product k width left right remaining (leftIndex + 1) next) 0 (2 * k - 1) = _
    rw [ih (leftIndex + 1) (by omega) next hnext]
    rw [hrightCoeffs, blockEval]
    grind

/-- Evaluating the block convolution on its zero-initialized polynomial gives
the product of the evaluations of the two inputs. -/
theorem convolveLeftCoeffs_zero_eval (product : List R → List R → List R)
    (k width : Nat) (f : List R → S) (X : S)
    (hadd : ∀ a b, a.length = width → b.length = width → f (List.zipWith (· + ·) a b) = f a + f b)
    (hmul : ∀ a b, a.length = width → b.length = width → f (product a b) = f a * f b)
    (hwidth : ∀ a b, a.length = width → b.length = width → (product a b).length = width)
    (hzero : f (List.replicate width 0) = 0)
    (left right : List R) (hx : left.length = k * width) (hy : right.length = k * width) :
    blockEval width f X
        (convolveLeftCoeffs product k width left right k 0 (List.replicate ((2 * k - 1) * width) 0))
        0 (2 * k - 1) =
      blockEval width f X left 0 k * blockEval width f X right 0 k := by
  rw [convolveLeftCoeffs_eval product k width f X hadd hmul hwidth left right hx hy k 0 (by omega) _ (by simp),
    blockEval_zero _ _ _ _ _ _ hzero (by simp)]
  grind

end FieldTowerVerification
