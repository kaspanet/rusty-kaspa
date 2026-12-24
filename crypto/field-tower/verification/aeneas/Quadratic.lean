import QuadraticLoop
import TowerUnique

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)
open TowerSpec.Tower

universe u v w

/-- The generated kernel on one quadratic level adds the tower product to the
original output and leaves scratch intact. -/
theorem add_product_quadratic_canonical_matches_tower {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] [DecidableEq R]
    (baseInst : FieldTower.Base B E) (base : B) (levels : Slice (Usize × Vec (Usize × Vec E)))
    (x y out scratch : Slice E) (repr : E → R)
    (terms : Vec (Usize × Vec E)) (r₀ r₁ : R)
    (hx : x.val.length = 2) (hy : y.val.length = 2) (hout : out.val.length = 2)
    (hlevel : levels.val.head? = some (2#usize, terms))
    (hterms : terms.val.map (fun p => (p.1.val, p.2.val.map repr)) =
      TowerSpec.sparse [[r₀], [r₁]])
    {P : E → Prop}
    (hmul : ∀ a b, P a → P b → baseInst.mul base a b ⦃ product => P product ∧ repr product = repr a * repr b ⦄)
    (haddMul : ∀ sum a b, P sum → P a → P b → baseInst.add_mul base sum a b
      ⦃ result => P result ∧ repr result = repr sum + repr a * repr b ⦄)
    (validTerms : ValidTerms P terms) (validX : AllCoeffs P x.val)
    (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product baseInst baseInst.corecloneCloneInst baseInst.corecmpPartialEqInst
      base levels 1#usize x y out scratch ⦃ result =>
        result.1.val.map repr =
          ((quadraticTower r₀ r₁).addElement
            (quadraticElement r₀ r₁ (repr (out.val[0]'(by omega))) (repr (out.val[1]'(by omega))))
            ((quadraticTower r₀ r₁).multiply (quadraticTower_valid r₀ r₁)
              (quadraticElement r₀ r₁ (repr (x.val[0]'(by omega))) (repr (x.val[1]'(by omega))))
              (quadraticElement r₀ r₁ (repr (y.val[0]'(by omega))) (repr (y.val[1]'(by omega)))))).val ∧
        result.2 = scratch ∧ AllCoeffs P result.1.val ⦄ := by
  obtain ⟨tail, selectedLevel⟩ := List.head?_eq_some_iff.mp hlevel
  have notZero : (1#usize) ≠ (0#usize) := by scalar_tac
  rw [FieldTower.Tower.add_product.eq_1, ite_eq_right notZero]
  apply spec_bind (Usize.sub_spec (x := 1#usize) (y := 1#usize) (Nat.le_refl _))
  intro i hi
  have iZero : i = (0#usize) := UScalar.eq_of_val_eq (by simpa using hi.1)
  subst i
  apply spec_bind (Slice.index_usize_spec levels (0#usize) (by simp [selectedLevel]))
  intro level hl
  have selected : level = (2#usize, terms) := by simpa [selectedLevel] using hl
  rw [selected, Aeneas.Std.uncurry_apply_pair]
  simp only [ite_true]
  apply spec_bind (Slice.index_usize_spec x (1#usize) (by simp [hx]))
  intro xHigh hxHigh
  apply spec_bind (Slice.index_usize_spec y (1#usize) (by simp [hy]))
  intro yHigh hyHigh
  have validXHigh := validX _ (List.mem_of_getElem hxHigh.symm)
  have validYHigh := validY _ (List.mem_of_getElem hyHigh.symm)
  apply spec_bind (hmul xHigh yHigh validXHigh validYHigh)
  intro high ⟨validHigh, hhigh⟩
  have lowBound : (0#usize).val < out.length := by simp [hout]
  apply spec_bind (Slice.index_mut_usize_spec out (0#usize) lowBound)
  rintro ⟨oldLow, setLow⟩ hlowPair
  change oldLow = out.val[(0#usize).val]'lowBound ∧ setLow = out.set (0#usize) at hlowPair
  apply spec_bind (Slice.index_usize_spec x (0#usize) (by simp [hx]))
  intro xLow hxLow
  apply spec_bind (Slice.index_usize_spec y (0#usize) (by simp [hy]))
  intro yLow hyLow
  have validXLow := validX _ (List.mem_of_getElem hxLow.symm)
  have validYLow := validY _ (List.mem_of_getElem hyLow.symm)
  apply spec_bind (haddMul oldLow xLow yLow (validOut _ (List.mem_of_getElem hlowPair.1.symm)) validXLow validYLow)
  intro low ⟨validLow, hlow⟩
  rw [hlowPair.2]
  have crossBound : (1#usize).val < (out.set (0#usize) low).length := by simp [hout]
  apply spec_bind (Slice.index_mut_usize_spec (out.set (0#usize) low) (1#usize) crossBound)
  rintro ⟨oldCross, setCross⟩ hcrossPair
  change oldCross = (out.set (0#usize) low).val[(1#usize).val]'crossBound ∧
    setCross = (out.set (0#usize) low).set (1#usize) at hcrossPair
  have validAfterLow : AllCoeffs P (out.set (0#usize) low).val := by
    rw [Slice.set_val_eq]
    exact validOut.set _ validLow
  apply spec_bind (haddMul oldCross xLow yHigh
    (validAfterLow _ (List.mem_of_getElem hcrossPair.1.symm)) validXLow validYHigh)
  intro crossPartial ⟨validPartial, hcrossPartial⟩
  apply spec_bind (haddMul crossPartial xHigh yLow validPartial validXHigh validYLow)
  intro cross ⟨validCross, hcross⟩
  rw [hcrossPair.2]
  have contents :
      ((out.set (0#usize) low).set (1#usize) cross).val = [low, cross] := by
    rw [Slice.set_val_eq, Slice.set_val_eq]
    change (out.val.set 0 low).set 1 cross = [low, cross]
    rw [List.eq_getElem_of_length_eq_two _ hout]
    rfl
  apply spec_bind (add_product_loop0_canonical_spec baseInst base repr haddMul
    ((out.set (0#usize) low).set (1#usize) cross) terms high (repr low) (repr cross) r₀ r₁
    (by simp [contents]) hterms validTerms (by rw [Slice.set_val_eq]; exact validAfterLow.set _ validCross) validHigh)
  intro result ⟨validResult, hresult⟩
  apply (spec_ok _).mpr
  refine ⟨?_, rfl, validResult⟩
  change xLow = x.val[0]'(by omega) at hxLow
  change xHigh = x.val[1]'(by omega) at hxHigh
  change yLow = y.val[0]'(by omega) at hyLow
  change yHigh = y.val[1]'(by omega) at hyHigh
  have oldLowVal : oldLow = out.val[0]'(by omega) := hlowPair.1
  have oldCrossVal : oldCross = out.val[1]'(by omega) := by
    rw [hcrossPair.1]
    simp [Slice.set_val_eq]
  simp only [TowerSpec.Tower.addElement, Subtype.coe_mk]
  rw [← quadraticShortcut_val_eq_multiply, hresult, hlow, hcross, hcrossPartial, hhigh,
    hxLow, hxHigh, hyLow, hyHigh, oldLowVal, oldCrossVal]
  simp only [quadraticShortcut, quadraticElement, List.zipWith, List.cons.injEq, and_true]
  constructor <;> simp only [Lean.Grind.Semiring.add_assoc]

theorem add_product_quadratic_matches_tower {B : Type u} {E : Type v} {R : Type w}
    [Lean.Grind.CommRing R] [DecidableEq R]
    (baseInst : FieldTower.Base B E) (base : B) (levels : Slice (Usize × Vec (Usize × Vec E)))
    (x y out scratch : Slice E) (repr : E → R)
    (terms : Vec (Usize × Vec E)) (r₀ r₁ : R)
    (hx : x.val.length = 2) (hy : y.val.length = 2) (hout : out.val.length = 2)
    (hlevel : levels.val.head? = some (2#usize, terms))
    (hterms : terms.val.map (fun p => (p.1.val, p.2.val.map repr)) =
      TowerSpec.sparse [[r₀], [r₁]])
    (hmul : ∀ a b, baseInst.mul base a b ⦃ product => repr product = repr a * repr b ⦄)
    (haddMul : ∀ sum a b, baseInst.add_mul base sum a b
      ⦃ result => repr result = repr sum + repr a * repr b ⦄) :
    FieldTower.Tower.add_product baseInst baseInst.corecloneCloneInst baseInst.corecmpPartialEqInst
      base levels 1#usize x y out scratch ⦃ result =>
        result.1.val.map repr =
          ((quadraticTower r₀ r₁).addElement
            (quadraticElement r₀ r₁ (repr (out.val[0]'(by omega))) (repr (out.val[1]'(by omega))))
            ((quadraticTower r₀ r₁).multiply (quadraticTower_valid r₀ r₁)
              (quadraticElement r₀ r₁ (repr (x.val[0]'(by omega))) (repr (x.val[1]'(by omega))))
              (quadraticElement r₀ r₁ (repr (y.val[0]'(by omega))) (repr (y.val[1]'(by omega)))))).val ∧
        result.2 = scratch ⦄ := by
  apply spec_mono (add_product_quadratic_canonical_matches_tower (P := fun _ => True)
    baseInst base levels x y out scratch repr terms r₀ r₁ hx hy hout hlevel hterms
    (fun a b _ _ => spec_mono (hmul a b) (fun _ h => ⟨True.intro, h⟩))
    (fun sum a b _ _ _ => spec_mono (haddMul sum a b) (fun _ h => ⟨True.intro, h⟩))
    (by simp [ValidTerms, AllCoeffs]) (by simp [AllCoeffs]) (by simp [AllCoeffs]) (by simp [AllCoeffs]))
  rintro result ⟨values, same, _⟩
  exact ⟨values, same⟩

#print axioms add_product_quadratic_matches_tower

end FieldTowerVerification
