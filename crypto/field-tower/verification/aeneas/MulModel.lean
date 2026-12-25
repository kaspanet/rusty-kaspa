import MulConvolutionMath
import MulReductionMath
import TowerUnique

namespace FieldTowerVerification

open TowerSpec TowerSpec.Tower

universe u
variable {R : Type u} [Lean.Grind.CommRing R] [DecidableEq R]

/-- Use tower multiplication on full-width operands. The default supplies a
total list function for the flat loop model. The loop bounds ensure that the
default is never used for a lower-level product. -/
def coefficientProduct (lower : Tower R) (valid : lower.Valid) (x y : List R) : List R :=
  if widths : x.length = lower.width ∧ y.length = lower.width then
    (lower.multiply valid ⟨x, widths.1⟩ ⟨y, widths.2⟩).val
  else lower.zeroElement.val

omit [DecidableEq R] in
theorem coefficientProduct_full (lower : Tower R) (valid : lower.Valid) (x y : List R)
    (hx : x.length = lower.width) (hy : y.length = lower.width) :
    coefficientProduct lower valid x y = (lower.multiply valid ⟨x, hx⟩ ⟨y, hy⟩).val := by
  unfold coefficientProduct
  rw [dite_eq_left ⟨hx, hy⟩]

omit [DecidableEq R] in
private theorem coefficientProduct_length (lower : Tower R) (valid : lower.Valid) (x y : List R) :
    (coefficientProduct lower valid x y).length = lower.width := by
  unfold coefficientProduct
  split
  · next h => exact (lower.multiply valid ⟨x, h.1⟩ ⟨y, h.2⟩).property
  · exact lower.zeroElement.property

/-- The sparse flat loops compute the unique result from the standalone tower
specification. The algebra uses evaluation in every realization of the tower. -/
theorem genericProduct_eq_add_product (lower : Tower R) (coeffs : List (List R))
    (valid : (Tower.step lower coeffs).Valid) (x y accumulator : (Tower.step lower coeffs).Element) :
    genericProduct (coefficientProduct lower valid.1) coeffs.length lower.width (sparse coeffs)
      x.val y.val accumulator.val = ((Tower.step lower coeffs).addElement accumulator
        ((Tower.step lower coeffs).multiply valid x y)).val := by
  let degree := coeffs.length
  let width := lower.width
  let product := coefficientProduct lower valid.1
  let zeros := List.replicate ((degree - 1) * width) (0 : R)
  let initial := accumulator.val ++ zeros
  let raw := convolveLeftCoeffs product degree width x.val y.val degree 0 initial
  let reduced := reduceBlocks product degree width (sparse coeffs) (degree - 1) raw
  have hk : 2 ≤ degree := valid.2.1
  have coeffWidths := valid.2.2.2
  have termCount : degree + (degree - 1) = 2 * degree - 1 := by omega
  have initialLen : initial.length = (2 * degree - 1) * width := by
    simp only [initial, List.length_append, accumulator.property, Tower.width, zeros, List.length_replicate]
    rw [← Nat.add_mul, termCount]
  have rawLen : raw.length = (2 * degree - 1) * width := by
    simpa only [raw, convolveLeftCoeffs_length] using initialLen
  have resultLen : reduced.length = (2 * degree - 1) * width := by
    simpa only [reduced, reduceBlocks_length] using rawLen
  have resultFits : degree * width ≤ (2 * degree - 1) * width := Nat.mul_le_mul_right _ (by omega)
  refine eq_of_eval_eq _ valid ?_ ((Tower.step lower coeffs).addElement accumulator
    ((Tower.step lower coeffs).multiply valid x y)).property ?_
  · change (reduced.take (degree * width)).length = degree * width
    exact List.length_take_of_le (resultFits.trans_eq resultLen.symm)
  intro S _ f point root
  let F := lower.eval f point
  let X := point lower.depth
  have addPreserves : ∀ a b, a.length = width → b.length = width → F (List.zipWith (· + ·) a b) = F a + F b :=
    fun a b ha hb => eval_addElement lower f point ⟨a, ha⟩ ⟨b, hb⟩
  have productPreserves : ∀ a b, a.length = width → b.length = width → F (product a b) = F a * F b := by
    intro a b ha hb
    unfold product
    rw [coefficientProduct_full lower valid.1 a b ha hb]
    exact eval_multiply lower valid.1 ⟨a, ha⟩ ⟨b, hb⟩ f point root.1
  have productWidth : ∀ a b, (product a b).length = width := coefficientProduct_length lower valid.1
  have zeroValue : F (List.replicate width 0) = 0 := eval_zeroElement lower f point
  have rootSparse : X ^ degree = evalSparse X F 0 (sparse coeffs) := by
    rw [evalSparse_sparse X F 0 width coeffs coeffWidths zeroValue]
    exact root.2
  have sparseShapes : ∀ term ∈ sparse coeffs, term.1 < degree ∧ term.2.length = width := by
    rintro ⟨i, coeff⟩ hterm
    exact ⟨sparse_lt hterm, coeffWidths coeff (List.mem_of_getElem? (sparse_mem_iff.mp hterm).1)⟩
  have rawLength : (degree + (degree - 1)) * width ≤ raw.length := by
    rw [termCount, rawLen]
  have reducedEval := reduceBlocks_eval product width degree (sparse coeffs) F X addPreserves productPreserves productWidth
    sparseShapes rootSparse (degree - 1) raw rawLength
  have convolvedEval := convolveLeftCoeffs_eval product degree width F X addPreserves productPreserves
    (fun a b _ _ => productWidth a b) x.val y.val x.property y.property degree 0 (by omega) initial initialLen
  have evalInitial : blockEval width F X initial 0 (2 * degree - 1) = blockEval width F X accumulator.val 0 degree := by
    rw [← termCount, blockEval_split width F X initial 0 degree (degree - 1), Nat.zero_add]
    have zeroAfter : blockEval width F X initial degree (degree - 1) = 0 := by
      have shift := blockEval_append_after width F X accumulator.val zeros degree 0 (degree - 1) accumulator.property
      change blockEval width F X initial degree (degree - 1) = _ at shift
      rw [shift, blockEval_zero width F X _ 0 _ zeroValue (by simp), Lean.Grind.Semiring.mul_zero]
    rw [zeroAfter, Lean.Grind.Semiring.add_zero,
      ← blockEval_take width F X initial 0 degree (degree * width) (by simp)]
    rw [show initial.take (degree * width) = accumulator.val from List.take_left' accumulator.property]
  have evalAsBlocks (a : List R) :
      (Tower.step lower coeffs).eval f point a = blockEval width F X a 0 degree := by
    rw [blockEval_eq_evalFrom, Nat.zero_mul, List.drop_zero]
    rfl
  change (Tower.step lower coeffs).eval f point (reduced.take (degree * width)) = _
  rw [eval_addElement, eval_multiply _ valid x y f point root,
    evalAsBlocks, evalAsBlocks accumulator.val, evalAsBlocks x.val, evalAsBlocks y.val,
    blockEval_take width F X reduced 0 degree (degree * width) (by simp)]
  change blockEval width F X (reduceBlocks product degree width (sparse coeffs) (degree - 1) raw) 0 degree = _
  rw [reducedEval, termCount, convolvedEval, evalInitial]

end FieldTowerVerification
