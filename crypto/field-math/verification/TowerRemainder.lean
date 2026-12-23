import TowerConvolution

namespace TowerSpec

universe u
variable {R : Type u} [Lean.Grind.CommRing R]

open TowerLaws (coeff productCoeff)

private theorem coeff_outside (xs : List R) (i : Nat) (h : xs.length ≤ i) :
    coeff xs i = 0 := by
  simp [coeff, List.getElem?_eq_none h]

/-- A convolution coefficient vanishes if every left coefficient that can
multiply a right coefficient at that power is zero. -/
private theorem productCoeff_zero_of_support (q r : List R) (m : Nat)
    (h : ∀ i, i ≤ m → m < i + r.length → coeff q i = 0) :
    productCoeff q r m = 0 := by
  induction q generalizing m with
  | nil => rfl
  | cons a q ih =>
    have headProduct : a * coeff r m = 0 := by
      by_cases hm : m < r.length
      · have hzero := h 0 (Nat.zero_le m) (by simpa using hm)
        change a = 0 at hzero
        rw [hzero, Lean.Grind.Semiring.zero_mul]
      · rw [coeff_outside r m (Nat.le_of_not_gt hm), Lean.Grind.Semiring.mul_zero]
    cases m with
    | zero => exact headProduct
    | succ m =>
      have tailProduct : productCoeff q r m = 0 := by
        apply ih
        intro i hi hr
        exact h (i + 1) (by omega) (by omega)
      rw [productCoeff, headProduct, tailProduct, Lean.Grind.AddCommMonoid.zero_add]

/-- A formal multiple of the monic modulus X^k - r(X) cannot be the difference
of two distinct coefficient lists of length k. The premise equates coefficients
of the difference, with absent coefficients interpreted as zero. -/
theorem bounded_remainder_unique (lhs rhs q r : List R)
    (hl : lhs.length = r.length) (hr : rhs.length = r.length)
    (formal : ∀ m, coeff lhs m - coeff rhs m =
      (if r.length ≤ m then coeff q (m - r.length) else 0) - productCoeff q r m) :
    lhs = rhs := by
  have descend (bound : Nat) :
      (∀ i, bound ≤ i → coeff q i = 0) → ∀ i, coeff q i = 0 := by
    induction bound with
    | zero =>
      intro upper i
      exact upper i (Nat.zero_le i)
    | succ bound ih =>
      intro upper
      apply ih
      intro i hi
      by_cases above : bound + 1 ≤ i
      · exact upper i above
      · have eqBound : i = bound := by omega
        subst i
        have hc : productCoeff q r (r.length + bound) = 0 := by
          apply productCoeff_zero_of_support
          intro j _ hj
          exact upper j (by omega)
        have hlOut : lhs.length ≤ r.length + bound := by omega
        have hrOut : rhs.length ≤ r.length + bound := by omega
        have hk : r.length ≤ r.length + bound := by omega
        have shift : r.length + bound - r.length = bound := by omega
        have equation := formal (r.length + bound)
        simp [coeff_outside lhs _ hlOut, coeff_outside rhs _ hrOut, hk, shift, hc] at equation
        grind
  have quotientZero := descend q.length (fun i hi => coeff_outside q i hi)
  apply List.ext_getElem (hl.trans hr.symm)
  intro i hiL hiR
  have hc : productCoeff q r i = 0 :=
    productCoeff_zero_of_support q r i (fun j _ _ => quotientZero j)
  have equation := formal i
  simp [quotientZero, hc] at equation
  have equalCoeff : coeff lhs i = coeff rhs i := by grind
  have getL : lhs[i]? = some lhs[i] := List.getElem?_eq_some_iff.mpr ⟨hiL, rfl⟩
  have getR : rhs[i]? = some rhs[i] := List.getElem?_eq_some_iff.mpr ⟨hiR, rfl⟩
  simpa [coeff, getL, getR] using equalCoeff

end TowerSpec

#print axioms TowerSpec.bounded_remainder_unique
