import TowerLaws
import TowerSparse

namespace FieldTowerVerification

universe u
variable {R S : Type u} [Lean.Grind.CommRing S]

/-- Evaluate the retained terms at their stored exponents, shifted by `offset`. -/
def evalSparse (X : S) (f : List R → S) (offset : Nat) : List (Nat × List R) → S
  | [] => 0
  | (i, coeff) :: terms => f coeff * X ^ (offset + i) + evalSparse X f offset terms

variable [Zero R] [DecidableEq R]

private theorem evalSparse_zipIdx (X : S) (f : List R → S) (offset start width : Nat)
    (coeffs : List (List R)) (coeffWidths : ∀ coeff ∈ coeffs, coeff.length = width)
    (hzero : f (List.replicate width 0) = 0) :
    evalSparse X f offset
        (((coeffs.zipIdx start).filter (fun p => p.1.any (fun x => decide (x ≠ 0)))).map Prod.swap) =
      TowerLaws.evalFrom X (offset + start) (coeffs.map f) := by
  induction coeffs generalizing start with
  | nil => rfl
  | cons coeff coeffs ih =>
    have htail : ∀ c ∈ coeffs, c.length = width := fun c hc => coeffWidths c (List.mem_cons_of_mem _ hc)
    have hrest := ih (start + 1) htail
    rw [← Nat.add_assoc] at hrest
    by_cases hnz : ∃ x ∈ coeff, x ≠ 0
    · have hhas : coeff.any (fun x => decide (x ≠ 0)) = true := by simpa using hnz
      simp only [List.zipIdx_cons, List.filter_cons, hhas, ite_true, List.map_cons, Prod.swap,
        evalSparse, TowerLaws.evalFrom]
      rw [hrest]
    · have hhas : coeff.any (fun x => decide (x ≠ 0)) = false := by simpa using hnz
      have hcoeff : coeff = List.replicate width 0 := by
        apply List.eq_replicate_iff.mpr
        refine ⟨coeffWidths coeff (List.mem_cons_self ..), ?_⟩
        intro x hx
        by_cases hx0 : x = 0
        · exact hx0
        · exact (hnz ⟨x, hx, hx0⟩).elim
      have hfzero : f coeff = 0 := by rw [hcoeff, hzero]
      simp only [List.zipIdx_cons, List.filter_cons, hhas, Bool.false_eq_true, ite_false,
        List.map_cons, TowerLaws.evalFrom, hfzero, Lean.Grind.Semiring.zero_mul,
        Lean.Grind.AddCommMonoid.zero_add]
      exact hrest

/-- Omitting zero coefficient blocks does not change polynomial evaluation. -/
theorem evalSparse_sparse (X : S) (f : List R → S) (offset width : Nat)
    (coeffs : List (List R)) (coeffWidths : ∀ coeff ∈ coeffs, coeff.length = width)
    (hzero : f (List.replicate width 0) = 0) :
    evalSparse X f offset (TowerSpec.sparse coeffs) = TowerLaws.evalFrom X offset (coeffs.map f) := by
  simpa only [TowerSpec.sparse, Nat.add_zero] using evalSparse_zipIdx X f offset 0 width coeffs coeffWidths hzero

end FieldTowerVerification
