import BaseSpec
import CoefficientValidity
import DescriptorSpec
import TowerBlocks

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open TowerSpec

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop}
    [Lean.Grind.CommRing R] [DecidableEq R]

private theorem nonzero_block_loop_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (block : Slice E)
    (zero : E) (hzero : repr zero = 0) (validZero : P zero)
    (validBlock : AllCoeffs P block.val) (i : Usize) :
    FieldTower.Tower.nonzero_row_loop base.corecmpPartialEqInst block zero i ⦃ result =>
      result = ((block.val.drop i.val).map repr).any (fun c => decide (c ≠ 0)) ⦄ := by
  rw [FieldTower.Tower.nonzero_row_loop.eq_1]
  by_cases hi : i.val < block.val.length
  · rw [ite_eq_left (show i < block.len by simpa using hi)]
    apply spec_bind (Slice.index_usize_spec block i hi)
    intro coefficient hcoefficient
    have validCoefficient : P coefficient := hcoefficient ▸ validBlock.getElem hi
    apply spec_bind (laws.ne coefficient zero validCoefficient validZero)
    intro nonzero hnonzero
    have hdrop : block.val.drop i.val = coefficient :: block.val.drop (i.val + 1) := by
      rw [List.drop_eq_getElem_cons hi, ← hcoefficient]
    rw [hzero] at hnonzero
    simp only [hdrop, List.map_cons, List.any_cons, ← hnonzero]
    cases nonzero
    · simp only [Bool.false_eq_true, ite_false, Bool.false_or]
      apply spec_bind (Usize.add_spec (x := i) (y := 1#usize) (by
        have := block.property
        simpa using (show i.val + 1 ≤ Usize.max by omega)))
      intro next hnext
      have hnext' : next.val = i.val + 1 := by simpa using hnext
      simpa only [← hnext'] using
        nonzero_block_loop_spec base b repr laws block zero hzero validZero validBlock next
    · simp
  · rw [ite_eq_right (show ¬ i < block.len by simpa using hi)]
    apply (spec_ok _).mpr
    rw [List.drop_of_length_le (Nat.le_of_not_gt hi)]
    rfl
termination_by block.val.length - i.val
decreasing_by omega

private theorem clone_block_spec (base : FieldTower.Base B E) (b : B) (repr : E → R)
    (laws : CanonicalArithmetic base b repr P) (block : Slice E) (validBlock : AllCoeffs P block.val) :
    alloc.slice.Slice.to_vec base.corecloneCloneInst block ⦃ v =>
      v.val.map repr = block.val.map repr ∧ AllCoeffs P v.val ⦄ := by
  unfold alloc.slice.Slice.to_vec Slice.clone List.clone
  simp only [bind_assoc_eq, bind_tc_ok]
  have hclone : ∀ i (hi : i < block.val.length),
      base.corecloneCloneInst.clone block.val[i] ⦃ c => P c ∧ repr c = repr (block.val[i]?.getD c) ⦄ := by
    intro i hi
    simpa [hi] using laws.clone (block.val[i]'hi) (validBlock.getElem hi)
  apply spec_bind (List.mapM_with_length_spec hclone)
  intro cloned hcloned
  apply (spec_ok _).mpr
  simp only [alloc.vec.Vec.val, Slice.from_val]
  constructor
  · apply List.ext_getElem
    · simp [cloned.property]
    · intro i hi hj
      rw [List.getElem_map, List.getElem_map]
      have hj' : i < block.val.length := by simpa using hj
      simpa [hj'] using (hcloned i (by simpa using hi)).2
  · intro x hx
    obtain ⟨i, hi, rfl⟩ := List.mem_iff_getElem.mp hx
    exact (hcloned i hi).1

private def sparseFrom (coeffs : List (List R)) (start : Nat) : List (Nat × List R) :=
  ((coeffs.zipIdx start).filter (fun (block, _) => block.any (fun x => decide (x ≠ 0)))).map Prod.swap

private theorem sparseFrom_cons (block : List R) (coeffs : List (List R)) (start : Nat) :
    sparseFrom (block :: coeffs) start =
      (if block.any (fun x => decide (x ≠ 0)) then [(start, block)] else []) ++
        sparseFrom coeffs (start + 1) := by
  simp only [sparseFrom, List.zipIdx_cons, List.filter_cons]
  split <;> simp [Prod.swap]

private theorem sparse_terms_loop_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (zero : E) (hzero : repr zero = 0)
    (validZero : P zero)
    (degree : Usize) (coefficients : Slice E) (terms : alloc.vec.Vec (Usize × alloc.vec.Vec E))
    (i : Usize) (count : Nat) (hdegree : 0 < degree.val)
    (hcoeff : coefficients.val.length = count * degree.val)
    (hterms : terms.val.length ≤ i.val) (hi : i.val + count ≤ Usize.max)
    (validCoefficients : AllCoeffs P coefficients.val) (validTerms : ValidTerms P terms) :
    FieldTower.Tower.sparse_terms_loop base base.corecloneCloneInst base.corecmpPartialEqInst
      coefficients degree zero terms i ⦃ result =>
        representedTerms repr result = representedTerms repr terms ++
          sparseFrom (blocks degree.val count (coefficients.val.map repr)) i.val ∧
        ValidTerms P result ⦄ := by
  induction count generalizing coefficients terms i with
  | zero =>
    have hempty : coefficients.val = [] := List.length_eq_zero_iff.mp (by simpa using hcoeff)
    rw [FieldTower.Tower.sparse_terms_loop.eq_1]
    simp [hempty, sparseFrom, blocks, validTerms]
  | succ count ih =>
    rw [FieldTower.Tower.sparse_terms_loop.eq_1]
    apply spec_bind (core.slice.Slice.is_empty_spec coefficients)
    intro empty hempty
    have hlength : coefficients.val.length = count * degree.val + degree.val :=
      hcoeff.trans (Nat.succ_mul count degree.val)
    have hnonempty : coefficients.val.length ≠ 0 := by omega
    have hle : degree.val ≤ coefficients.val.length := by omega
    have hempty' : empty = false := by simpa [Slice.length, hnonempty] using hempty
    simp only [hempty', Bool.false_eq_true, ite_false]
    apply spec_bind (core.slice.Slice.split_at.spec coefficients degree hle)
    rintro ⟨block, rest⟩ ⟨hblock, hrest, htake, hdrop⟩
    rw [Aeneas.Std.uncurry_apply_pair]
    change rest.val.length = coefficients.val.length - degree.val at hrest
    have validBlock : AllCoeffs P block.val := htake ▸ validCoefficients.take degree.val
    have validRest : AllCoeffs P rest.val := hdrop ▸ validCoefficients.drop degree.val
    unfold FieldTower.Tower.nonzero_row
    apply spec_bind (nonzero_block_loop_spec base b repr laws block zero hzero validZero validBlock 0#usize)
    intro nonzero hnonzero
    have hnonzero' : nonzero = (block.val.map repr).any (fun x => decide (x ≠ 0)) := by
      simpa using hnonzero
    have hpush : (if nonzero then
        (do let v ← alloc.slice.Slice.to_vec base.corecloneCloneInst block
            alloc.vec.Vec.push terms (i, v))
        else Result.ok terms) ⦃ next =>
        next.val.length ≤ i.val + 1 ∧ ValidTerms P next ∧
          representedTerms repr next = representedTerms repr terms ++
            (if nonzero then [(i.val, block.val.map repr)] else []) ⦄ := by
      split
      · apply spec_bind (clone_block_spec base b repr laws block validBlock)
        rintro blockVec ⟨hblockVec, validBlockVec⟩
        apply spec_mono (alloc.vec.Vec.push_spec terms (i, blockVec) (by omega))
        intro next hnext
        simp only [hnext, List.length_append, List.length_singleton]
        refine ⟨by omega, ?_, by simp [representedTerms, hnext, hblockVec]⟩
        intro term ht
        rw [hnext] at ht
        rcases List.mem_append.mp ht with ht | ht
        · exact validTerms term ht
        · obtain rfl := List.mem_singleton.mp ht
          exact validBlockVec
      · simp [show terms.val.length ≤ i.val + 1 by omega, validTerms]
    apply spec_bind hpush
    intro next hnext
    apply spec_bind (Usize.add_spec (x := i) (y := 1#usize) (by
      simpa using (show i.val + 1 ≤ Usize.max by omega)))
    intro nextIndex hnextIndex
    have hnextIndex' : nextIndex.val = i.val + 1 := by simpa using hnextIndex
    apply spec_mono (ih rest next nextIndex (by omega) (by omega) (by omega) validRest hnext.2.1)
    rintro result ⟨hresult, validResult⟩
    refine ⟨?_, validResult⟩
    rw [hresult, hnext.2.2, hnextIndex', List.append_assoc, blocks, sparseFrom_cons, hnonzero',
      htake, hdrop, List.map_take, List.map_drop]

/-- Rust keeps each nonzero block with its original index, in descriptor order. -/
theorem sparse_terms_matches_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (laws : CanonicalArithmetic base b repr P) (zero : E) (hzero : repr zero = 0)
    (validZero : P zero) (degree : Usize)
    (coefficients : Slice E) (count : Nat) (hdegree : 0 < degree.val)
    (hcoeff : coefficients.val.length = count * degree.val) (validCoefficients : AllCoeffs P coefficients.val) :
    FieldTower.Tower.sparse_terms base base.corecloneCloneInst base.corecmpPartialEqInst
      coefficients degree zero ⦃ result =>
        representedTerms repr result = sparse (blocks degree.val count (coefficients.val.map repr)) ∧
        ValidTerms P result ⦄ := by
  have hcount : count ≤ Usize.max :=
    Nat.le_trans (by
      rw [hcoeff]
      exact Nat.le_mul_of_pos_right count hdegree) coefficients.property
  unfold FieldTower.Tower.sparse_terms
  simpa [representedTerms, sparseFrom, sparse] using sparse_terms_loop_spec base b repr laws zero hzero validZero
    degree coefficients (alloc.vec.Vec.new _) 0#usize count hdegree hcoeff
    (by simp) (by simpa using hcount) validCoefficients (by simp [ValidTerms])

end FieldTowerVerification
