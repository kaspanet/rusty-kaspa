import MulConvolution
import TowerBlocks

namespace FieldTowerVerification

universe u v
variable {R : Type u} {S : Type v} [Lean.Grind.CommRing S]

/-- Ordinary low-first polynomial evaluation over consecutive blocks. -/
def blockEval (width : Nat) (f : List R → S) (X : S) (xs : List R) : Nat → Nat → S
  | _, 0 => 0
  | first, count + 1 => f (coefficientBlock width first xs) * X ^ first +
    blockEval width f X xs (first + 1) count

theorem blockEval_eq_evalFrom (width : Nat) (f : List R → S) (X : S)
    (xs : List R) (first count : Nat) :
    blockEval width f X xs first count = TowerLaws.evalFrom X first
      ((TowerSpec.blocks width count (xs.drop (first * width))).map f) := by
  induction count generalizing first with
  | zero => rfl
  | succ count ih =>
    simp only [blockEval, coefficientBlock_take_drop, ih, TowerSpec.blocks, List.map_cons, TowerLaws.evalFrom]
    rw [List.drop_drop, show first * width + width = (first + 1) * width by rw [Nat.add_mul, Nat.one_mul]]

theorem blockEval_split (width : Nat) (f : List R → S) (X : S) (xs : List R)
    (first a b : Nat) :
    blockEval width f X xs first (a + b) =
      blockEval width f X xs first a + blockEval width f X xs (first + a) b := by
  induction a generalizing first with
  | zero => simp [blockEval, Lean.Grind.AddCommMonoid.zero_add]
  | succ a ih =>
    rw [show a + 1 + b = a + b + 1 by omega, blockEval, blockEval, ih]
    rw [show first + 1 + a = first + (a + 1) by omega]
    grind

theorem blockEval_append_after (width : Nat) (f : List R → S) (X : S)
    (low high : List R) (degree first count : Nat) (h : low.length = degree * width) :
    blockEval width f X (low ++ high) (degree + first) count =
      X ^ degree * blockEval width f X high first count := by
  induction count generalizing first with
  | zero => simp only [blockEval, Lean.Grind.Semiring.mul_zero]
  | succ count ih =>
    have block : coefficientBlock width (degree + first) (low ++ high) = coefficientBlock width first high := by
      rw [coefficientBlock_take_drop, coefficientBlock_take_drop, Nat.add_mul, ← h, List.drop_length_add_append]
    simp only [blockEval, block, Lean.Grind.Semiring.pow_add]
    rw [Nat.add_assoc, ih]
    grind

theorem addCoefficientBlock_length [Add R] (width index : Nat) (polynomial value : List R) :
    (addCoefficientBlock width index polynomial value).length = polynomial.length := by
  simp [addCoefficientBlock]

private theorem add_block_projection [Add R] (width index i : Nat) (polynomial value : List R)
    (hv : value.length = width) (indexFits : (index + 1) * width ≤ polynomial.length)
    (queryFits : (i + 1) * width ≤ polynomial.length) :
    coefficientBlock width i (addCoefficientBlock width index polynomial value) =
      if i = index then List.zipWith (· + ·) (coefficientBlock width i polynomial) value
      else coefficientBlock width i polynomial := by
  let sum := List.zipWith (· + ·) (coefficientBlock width index polynomial) value
  have sumLen : sum.length = width := by simp [sum, coefficientBlock_length _ _ _ indexFits, hv]
  let replaced := addCoefficientBlock width index polynomial value
  have hlen : replaced.length = polynomial.length := addCoefficientBlock_length _ _ _ _
  have outLen : (coefficientBlock width i replaced).length = width :=
    coefficientBlock_length _ _ _ (queryFits.trans_eq hlen.symm)
  have srcLen : (coefficientBlock width i polynomial).length = width :=
    coefficientBlock_length _ _ _ queryFits
  change coefficientBlock width i replaced = _
  apply List.ext_getElem?
  intro c
  by_cases hc : c < width
  · have destination : i * width + c < (i + 1) * width := by
      rw [Nat.add_mul, Nat.one_mul]
      omega
    change (replaced.slice (i * width) ((i + 1) * width))[c]? = _
    rw [List.getElem?_slice _ _ _ _ ⟨queryFits.trans_eq hlen.symm, destination⟩]
    change (polynomial.setSlice! (index * width) sum)[i * width + c]? = _
    by_cases same : i = index
    · subst i
      rw [ite_eq_left rfl, List.setSlice!_getElem?_middle _ _ _ _ ⟨by omega, by omega, by omega⟩]
      simp [sum]
    · rw [ite_eq_right same, List.setSlice!_getElem?_same]
      · exact (List.getElem?_slice _ _ _ _ ⟨queryFits, destination⟩).symm
      · cases Nat.lt_or_gt_of_ne same with
        | inl lt => exact Or.inl (destination.trans_le (Nat.mul_le_mul_right _ (by omega)))
        | inr gt =>
          refine Or.inr ?_
          have separate : (index + 1) * width ≤ i * width := Nat.mul_le_mul_right _ (by omega)
          rw [Nat.add_mul, Nat.one_mul] at separate
          omega
  · rw [List.getElem?_eq_none (by omega)]
    by_cases same : i = index
    · subst i
      rw [ite_eq_left rfl]
      exact (List.getElem?_eq_none (show sum.length ≤ c by omega)).symm
    · rw [ite_eq_right same, List.getElem?_eq_none (by omega)]

theorem blockEval_add [Add R] (width : Nat) (f : List R → S) (X : S) (polynomial value : List R)
    (index first count : Nat)
    (hadd : ∀ a b, a.length = width → b.length = width → f (List.zipWith (· + ·) a b) = f a + f b)
    (hv : value.length = width) (dstFits : (index + 1) * width ≤ polynomial.length)
    (evalFits : (first + count) * width ≤ polynomial.length) :
    blockEval width f X (addCoefficientBlock width index polynomial value) first count =
      blockEval width f X polynomial first count +
        (if first ≤ index ∧ index < first + count then f value * X ^ index else 0) := by
  induction count generalizing first with
  | zero =>
    simp only [blockEval, ite_eq_right (show ¬(first ≤ index ∧ index < first) by omega),
      Lean.Grind.Semiring.add_zero]
  | succ count ih =>
    have firstFits : (first + 1) * width ≤ polynomial.length :=
      (Nat.mul_le_mul_right _ (by omega)).trans evalFits
    have restFits : (first + 1 + count) * width ≤ polynomial.length := by
      simpa only [show first + 1 + count = first + (count + 1) by omega] using evalFits
    simp only [blockEval]
    rw [ih _ restFits, add_block_projection _ _ _ _ _ hv dstFits firstFits]
    by_cases same : first = index
    · subst first
      rw [ite_eq_left rfl, ite_eq_right (by omega), ite_eq_left (by omega),
        hadd _ _ (coefficientBlock_length _ _ _ dstFits) hv]
      grind
    · have equivalent : (first + 1 ≤ index ∧ index < first + 1 + count) ↔
        (first ≤ index ∧ index < first + (count + 1)) := by omega
      rw [ite_eq_right same, if_congr equivalent rfl rfl]
      grind

theorem blockEval_zero [Zero R] (width : Nat) (f : List R → S) (X : S) (n first count : Nat)
    (hzero : f (List.replicate width 0) = 0) (fits : (first + count) * width ≤ n) :
    blockEval width f X (List.replicate n 0) first count = 0 := by
  induction count generalizing first with
  | zero => rfl
  | succ count ih =>
    have headFits : (first + 1) * width ≤ n := (Nat.mul_le_mul_right _ (by omega)).trans fits
    have tailFits : (first + 1 + count) * width ≤ n := by
      simpa only [show first + 1 + count = first + (count + 1) by omega] using fits
    have firstBlock : coefficientBlock width first (List.replicate n (0 : R)) = List.replicate width 0 := by
      rw [Nat.add_mul, Nat.one_mul] at headFits
      simp only [coefficientBlock_take_drop, List.drop_replicate, List.take_replicate]
      rw [Nat.min_eq_left (by omega)]
    simp only [blockEval, firstBlock, hzero, ih _ tailFits, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero]

theorem coefficientBlock_take (xs : List R) (width i boundary : Nat)
    (fits : (i + 1) * width ≤ boundary) :
    coefficientBlock width i (xs.take boundary) = coefficientBlock width i xs := by
  rw [Nat.add_mul, Nat.one_mul] at fits
  simp only [coefficientBlock_take_drop, List.drop_take, List.take_take]
  rw [Nat.min_eq_left (by omega)]

theorem blockEval_take (width : Nat) (f : List R → S) (X : S) (xs : List R)
    (first count boundary : Nat) (fits : (first + count) * width ≤ boundary) :
    blockEval width f X (xs.take boundary) first count = blockEval width f X xs first count := by
  induction count generalizing first with
  | zero => rfl
  | succ count ih =>
    have headFits : (first + 1) * width ≤ boundary := (Nat.mul_le_mul_right _ (by omega)).trans fits
    have tailFits : (first + 1 + count) * width ≤ boundary := by
      simpa only [show first + 1 + count = first + (count + 1) by omega] using fits
    rw [blockEval, blockEval, coefficientBlock_take _ _ _ _ headFits, ih _ tailFits]

end FieldTowerVerification
