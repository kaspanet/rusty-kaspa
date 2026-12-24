import Proofs
import TowerSparse

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)

universe u v w

variable {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R]

private theorem vec_index {A : Type v} (v : Vec A) (i : Usize) (hi : i.val < v.val.length) :
    alloc.vec.Vec.index (core.slice.index.SliceIndexUsizeSlice A) v i
      ⦃ x => x = v.val[i.val] ⦄ := by
  exact Slice.index_usize_spec v.slice i hi

private theorem represented_at (repr : E → R) (xs : List E) (i : Nat) (hi : i < xs.length)
    (x : E) (hx : x = xs[i]) : repr x = ((xs.map repr)[i]?).getD 0 := by
  rw [hx, List.getElem?_map, List.getElem?_eq_getElem hi]
  rfl

private theorem loop0_done (baseInst : FieldTower.Base B E) (base : B)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (term : Usize)
    (reached : terms.val.length ≤ term.val) (post : Slice E → Prop) (satisfied : post out) :
    FieldTower.Tower.add_product_loop baseInst base out terms high term ⦃ result => post result ⦄ := by
  have finished : ¬ term < terms.len := by
    change ¬ term.val < terms.len.val
    rw [alloc.vec.Vec.len_val]
    exact Nat.not_lt_of_ge reached
  rw [FieldTower.Tower.add_product_loop.eq_1, ite_eq_right finished]
  exact (spec_ok _).mpr satisfied

private theorem loop0_step (baseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    {P : E → Prop} (haddMul : ∀ sum a b, P sum → P a → P b → baseInst.add_mul base sum a b
      ⦃ result => P result ∧ repr result = repr sum + repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (term next index : Usize)
    (coefficients : Vec E) (c : R)
    (entry : terms.val[term.val]? = some (index, coefficients))
    (hcoeff : coefficients.val.map repr = [c])
    (outBound : index.val < out.val.length) (indexBound : index.val < 2) (advanced : next.val = term.val + 1)
    (validTerms : ValidTerms P terms) (validOut : AllCoeffs P out.val) (validHigh : P high)
    (post : Slice E → Prop)
    (proceed : ∀ updated : Slice E, AllCoeffs P updated.val → updated.val.map repr =
      (out.val.map repr).set index.val (((out.val.map repr)[index.val]?).getD 0 + c * repr high) →
        FieldTower.Tower.add_product_loop baseInst base updated terms high next
          ⦃ result => post result ⦄) :
    FieldTower.Tower.add_product_loop baseInst base out terms high term ⦃ result => post result ⦄ := by
  obtain ⟨termBound, hentry⟩ := List.getElem?_eq_some_iff.mp entry
  have loopBound : term < terms.len := by
    change term.val < terms.len.val
    rw [alloc.vec.Vec.len_val]
    exact termBound
  have coeffWidth : coefficients.val.length = 1 := by
    simpa using congrArg List.length hcoeff
  have coeffBound : (0#usize).val < coefficients.val.length := by simp [coeffWidth]
  rw [FieldTower.Tower.add_product_loop.eq_1, ite_eq_left loopBound]
  apply spec_bind (vec_index terms term termBound)
  intro row hrow
  rw [hrow, hentry]
  apply spec_bind (reduction_index_spec (2#usize) (2#usize) index (by simpa using indexBound) (by simp))
  intro dest hdest
  have sameIndex : dest = index := UScalar.eq_of_val_eq (by simpa using hdest.1)
  subst dest
  apply spec_bind (Slice.index_mut_usize_spec out index outBound)
  rintro ⟨old, setter⟩ hpair
  change old = out.val[index.val]'outBound ∧ setter = out.set index at hpair
  apply spec_bind (vec_index coefficients (0#usize) coeffBound)
  intro coefficient hcoefficient
  have coeffValue : repr coefficient = c := by
    have hh := represented_at repr coefficients.val (0#usize).val coeffBound coefficient hcoefficient
    simpa [hcoeff] using hh
  rw [hpair.2]
  have canonicalCoefficient := validTerms (index, coefficients) (List.mem_of_getElem? entry)
  apply spec_bind (haddMul old coefficient high (validOut _ (List.mem_of_getElem hpair.1.symm))
    (canonicalCoefficient _ (List.mem_of_getElem hcoefficient.symm)) validHigh)
  intro sum ⟨canonicalSum, hsum⟩
  have addBound : term.val + (1#usize).val ≤ Usize.max := by
    have nextBound : next.val ≤ Usize.max := by scalar_tac
    simpa [advanced] using nextBound
  apply spec_bind (Usize.add_spec addBound)
  intro counter hcounter
  have same : counter = next := UScalar.eq_of_val_eq (by simpa [advanced] using hcounter)
  rw [same]
  apply proceed _ (by rw [Slice.set_val_eq]; exact validOut.set _ canonicalSum)
  rw [Slice.set_val_eq, List.map_set, hsum, coeffValue,
    represented_at repr out.val index.val outBound old hpair.1]


private theorem loop0_at (baseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    {P : E → Prop} (haddMul : ∀ sum a b, P sum → P a → P b → baseInst.add_mul base sum a b
      ⦃ result => P result ∧ repr result = repr sum + repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (term next : Usize)
    (i : Nat) (c d₀ d₁ : R) (hout : out.val.map repr = [d₀, d₁])
    (entry : (terms.val.map (fun p => (p.1.val, p.2.val.map repr)))[term.val]? = some (i, [c]))
    (indexBound : i < 2) (advanced : next.val = term.val + 1)
    (validTerms : ValidTerms P terms) (validOut : AllCoeffs P out.val) (validHigh : P high)
    (post : Slice E → Prop)
    (proceed : ∀ updated : Slice E, AllCoeffs P updated.val → updated.val.map repr =
      [d₀, d₁].set i (([d₀, d₁][i]?).getD 0 + c * repr high) →
        FieldTower.Tower.add_product_loop baseInst base updated terms high next
          ⦃ result => post result ⦄) :
    FieldTower.Tower.add_product_loop baseInst base out terms high term ⦃ result => post result ⦄ := by
  rw [List.getElem?_map] at entry
  cases actual : terms.val[term.val]? with
  | none => simp [actual] at entry
  | some pair =>
    obtain ⟨index, coefficients⟩ := pair
    have represented : index.val = i ∧ coefficients.val.map repr = [c] := by
      simpa [actual] using entry
    have outWidth : out.val.length = 2 := by
      simpa using congrArg List.length hout
    have outBound : index.val < out.val.length := by
      simpa only [represented.1, outWidth] using indexBound
    refine loop0_step baseInst base repr haddMul out terms high term next index coefficients c
      actual represented.2 outBound (represented.1.symm ▸ indexBound) advanced validTerms validOut validHigh post ?_
    intro updated canonical hupdate
    exact proceed updated canonical (by simpa only [hout, represented.1] using hupdate)

/-- The generated quadratic loop applies each retained reduction coefficient to
its original position. Missing coefficients contribute zero. -/
theorem add_product_loop0_canonical_spec [DecidableEq R]
    (BaseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    {P : E → Prop} (haddMul : ∀ sum a b, P sum → P a → P b → BaseInst.add_mul base sum a b
      ⦃ result => P result ∧ repr result = repr sum + repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (d₀ d₁ r₀ r₁ : R)
    (hout : out.val.map repr = [d₀, d₁])
    (hterms : terms.val.map (fun p => (p.1.val, p.2.val.map repr)) =
      TowerSpec.sparse [[r₀], [r₁]])
    (validTerms : ValidTerms P terms) (validOut : AllCoeffs P out.val) (validHigh : P high) :
    FieldTower.Tower.add_product_loop BaseInst base out terms high 0#usize
      ⦃ result => AllCoeffs P result.val ∧ result.val.map repr = [d₀ + r₀ * repr high, d₁ + r₁ * repr high] ⦄ := by
  let represented := terms.val.map (fun p => (p.1.val, p.2.val.map repr))
  change represented = _ at hterms
  have lengthOf {rows : List (Nat × List R)} (shape : represented = rows) :
      terms.val.length = rows.length := by
    simpa only [represented, List.length_map] using congrArg List.length shape
  by_cases zero₀ : r₀ = 0 <;> by_cases zero₁ : r₁ = 0
  · have shape : represented = [] := by simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_done BaseInst base out terms high 0#usize (by simp [lengthOf shape]) _ ⟨validOut, ?_⟩
    simpa [zero₀, zero₁, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] using hout
  · have shape : represented = [(1, [r₁])] := by
      simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_at BaseInst base repr haddMul out terms high 0#usize 1#usize 1 r₁
      d₀ d₁ hout ?_ (by simp) (by simp) validTerms validOut validHigh _ ?_
    · change represented[(0#usize).val]? = _
      rw [shape]
      simp
    · intro updated canonical hupdate
      refine loop0_done BaseInst base updated terms high 1#usize (by simp [lengthOf shape]) _ ⟨canonical, ?_⟩
      simpa [zero₀, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] using hupdate
  · have shape : represented = [(0, [r₀])] := by
      simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_at BaseInst base repr haddMul out terms high 0#usize 1#usize 0 r₀
      d₀ d₁ hout ?_ (by simp) (by simp) validTerms validOut validHigh _ ?_
    · change represented[(0#usize).val]? = _
      rw [shape]
      simp
    · intro updated canonical hupdate
      refine loop0_done BaseInst base updated terms high 1#usize (by simp [lengthOf shape]) _ ⟨canonical, ?_⟩
      simpa [zero₁, Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero] using hupdate
  · have shape : represented = [(0, [r₀]), (1, [r₁])] := by
      simpa [TowerSpec.sparse, zero₀, zero₁] using hterms
    refine loop0_at BaseInst base repr haddMul out terms high 0#usize 1#usize 0 r₀
      d₀ d₁ hout ?_ (by simp) (by simp) validTerms validOut validHigh _ ?_
    · change represented[(0#usize).val]? = _
      rw [shape]
      simp
    · intro afterFirst canonical hfirst
      have firstOutput : afterFirst.val.map repr = [d₀ + r₀ * repr high, d₁] := by
        simpa using hfirst
      refine loop0_at BaseInst base repr haddMul afterFirst terms high 1#usize 2#usize 1 r₁
        _ _ firstOutput ?_ (by simp) (by simp) validTerms canonical validHigh _ ?_
      · change represented[(1#usize).val]? = _
        rw [shape]
        simp
      · intro updated canonical hupdate
        refine loop0_done BaseInst base updated terms high 2#usize (by simp [lengthOf shape]) _ ⟨canonical, ?_⟩
        simpa using hupdate

theorem add_product_loop0_spec [DecidableEq R]
    (BaseInst : FieldTower.Base B E) (base : B) (repr : E → R)
    (haddMul : ∀ sum a b, BaseInst.add_mul base sum a b
      ⦃ result => repr result = repr sum + repr a * repr b ⦄)
    (out : Slice E) (terms : Vec (Usize × Vec E)) (high : E) (d₀ d₁ r₀ r₁ : R)
    (hout : out.val.map repr = [d₀, d₁])
    (hterms : terms.val.map (fun p => (p.1.val, p.2.val.map repr)) =
      TowerSpec.sparse [[r₀], [r₁]]) :
    FieldTower.Tower.add_product_loop BaseInst base out terms high 0#usize
      ⦃ result => result.val.map repr = [d₀ + r₀ * repr high, d₁ + r₁ * repr high] ⦄ := by
  apply spec_mono (add_product_loop0_canonical_spec (P := fun _ => True) BaseInst base repr
    (fun sum a b _ _ _ => spec_mono (haddMul sum a b) (fun _ h => ⟨True.intro, h⟩))
    out terms high d₀ d₁ r₀ r₁ hout hterms (by simp [ValidTerms, AllCoeffs])
    (by simp [AllCoeffs]) True.intro)
  exact fun _ h => h.2

#print axioms add_product_loop0_spec

end FieldTowerVerification
