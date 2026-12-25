import MulGeneric
import MulModel
import Quadratic
import TowerLevels
import CanonicalLaws

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open Aeneas.Std.alloc.vec (Vec)
open TowerSpec TowerSpec.Tower

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} [Lean.Grind.CommRing R] [DecidableEq R]

private theorem mul_dispatch_generic (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (t k : Usize) (terms : Vec (Usize × Vec E))
    (x y out scratch : Slice E) (ht : 0 < t.val) (branch : t ≠ 1#usize ∨ k ≠ 2#usize)
    (lookup : levels.val[t.val - 1]? = some (k, terms)) (post : Slice E × Slice E → Prop)
    (generic : FieldTower.Tower.add_product_generic ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out scratch (k, terms) ⦃ post ⦄) :
    FieldTower.Tower.add_product ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out scratch ⦃ post ⦄ := by
  have notZero : t ≠ 0#usize := by
    intro eq
    simp [eq] at ht
  rw [FieldTower.Tower.add_product.eq_1, ite_eq_right notZero]
  have predBound : (1#usize).val ≤ t.val := by simpa using show 1 ≤ t.val by omega
  apply spec_bind (Usize.sub_spec predBound)
  intro i hi
  have iVal : i.val = t.val - 1 := by simpa using hi.1
  rw [← iVal] at lookup
  obtain ⟨bound, entry⟩ := List.getElem?_eq_some_iff.mp lookup
  apply spec_bind (Slice.index_usize_spec levels i bound)
  intro level hlevel
  rw [hlevel, entry, Aeneas.Std.uncurry_apply_pair]
  by_cases first : t = 1#usize
  · rw [ite_eq_left first, ite_eq_right (branch.resolve_left (not_not.mpr first))]
    exact generic
  · rw [ite_eq_right first]
    exact generic

private theorem add_product_quadratic_widths (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R) {P : E → Prop}
    (laws : CanonicalArithmetic ops base repr P)
    (lower : Tower R) (coeffs : List (List R)) (valid : (Tower.step lower coeffs).Valid)
    (lowerZero : lower.depth = 0) (coeffCount : coeffs.length = 2) (terms : Vec (Usize × Vec E))
    (firstLevel : levels.val.head? = some (2#usize, terms))
    (rule : representedTerms repr terms = sparse coeffs) (x y out scratch : Slice E)
    (hx : x.length = (Tower.step lower coeffs).width) (hy : y.length = (Tower.step lower coeffs).width)
    (hout : out.length = (Tower.step lower coeffs).width) (validTerms : ValidTerms P terms)
    (validX : AllCoeffs P x.val) (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels 1#usize x y out scratch ⦃ result =>
        result.1.length = (Tower.step lower coeffs).width ∧ result.2.length = scratch.length ∧
          AllCoeffs P result.1.val ∧
          result.1.val.map repr = List.zipWith (· + ·) (out.val.map repr)
            (coefficientProduct (Tower.step lower coeffs) valid (x.val.map repr) (y.val.map repr)) ⦄ := by
  cases lower with
  | step lower previous => simp [Tower.depth] at lowerZero
  | base =>
    let c₀ := coeffs[0]'(by omega)
    let c₁ := coeffs[1]'(by omega)
    have width₀ : c₀.length = 1 := valid.2.2.2 _ (List.getElem_mem (by omega))
    have width₁ : c₁.length = 1 := valid.2.2.2 _ (List.getElem_mem (by omega))
    obtain ⟨a, hc₀⟩ := List.length_eq_one_iff.mp width₀
    obtain ⟨b, hc₁⟩ := List.length_eq_one_iff.mp width₁
    have coeffsEq : coeffs = [[a], [b]] := by
      have h : coeffs = [c₀, c₁] := List.eq_getElem_of_length_eq_two coeffs coeffCount
      simpa only [hc₀, hc₁] using h
    clear hc₀ hc₁ width₀ width₁ c₀ c₁
    subst coeffs
    have xTwo : x.val.length = 2 := hx
    have yTwo : y.val.length = 2 := hy
    have outTwo : out.val.length = 2 := hout
    apply spec_mono (add_product_quadratic_canonical_matches_tower ops base levels x y out scratch repr terms a b
      xTwo yTwo outTwo firstLevel rule laws.mul laws.add_mul validTerms validX validY validOut)
    intro result ⟨values, scratchSame, canonical⟩
    have resultLen := congrArg List.length values
    simp only [List.length_map] at resultLen
    refine ⟨resultLen, congrArg Slice.length scratchSame, canonical, ?_⟩
    have mapped (xs : Slice E) (h : xs.val.length = 2) :
        xs.val.map repr = [repr xs.val[0], repr xs.val[1]] :=
      congrArg (List.map repr) (List.eq_getElem_of_length_eq_two xs.val h)
    rw [coefficientProduct_full _ valid _ _ (by simpa using hx) (by simpa using hy), values]
    simp only [TowerSpec.Tower.addElement, quadraticElement, Subtype.coe_mk]
    rw [mapped out outTwo]
    congr 3
    · exact Subtype.ext (mapped x xTwo).symm
    · exact Subtype.ext (mapped y yTwo).symm

private theorem mul_product_at (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R) {P : E → Prop}
    (laws : CanonicalArithmetic ops base repr P)
    (p : Tower R) (hp : p.Valid)
    (hlevels : (levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))).take p.depth = levelsOf p)
    (wordBound : 2 * p.width ≤ Usize.max) (validLevels : ValidLevels P levels.val) :
    ProductAt ops base levels repr P p.depth p.width (coefficientProduct p hp) := by
  induction p with
  | base =>
    intro t x y out scratch ht hx hy hout _ validX validY validOut
    have zero : t = 0#usize := UScalar.eq_of_val_eq (by simpa [Tower.depth] using ht)
    subst t
    apply spec_mono (add_product_base_canonical_matches_tower ops base levels x y out scratch repr
      hx hy hout laws.add_mul validX validY validOut)
    intro result ⟨values, sameScratch, canonical⟩
    have hlen := congrArg List.length values
    simp only [List.length_map] at hlen
    refine ⟨?_, congrArg Slice.length sameScratch, canonical, ?_⟩
    · simpa [TowerSpec.Tower.addElement, TowerSpec.Tower.multiply, TowerSpec.Tower.width,
        show out.val.length = 1 from hout] using hlen
    · rw [coefficientProduct_full _ hp _ _ (by simpa using hx) (by simpa using hy)]
      exact values
  | step lower coeffs ih =>
    intro t x y out scratch ht hx hy hout hscratch validX validY validOut
    let represented := levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))
    change represented.take (Tower.step lower coeffs).depth = levelsOf (Tower.step lower coeffs) at hlevels
    have lowerLevels : represented.take lower.depth = levelsOf lower := by
      have cut := congrArg (List.take lower.depth) hlevels
      rw [Tower.depth, List.take_take, Nat.min_eq_left (Nat.le_succ _), levelsOf,
        List.take_left' (levelsOf_length lower)] at cut
      exact cut
    have top := congrArg (fun ls : List (Nat × List (Nat × List R)) => ls[lower.depth]?) hlevels
    rw [Tower.depth, List.getElem?_take_of_lt (Nat.lt_succ_self _), levelsOf,
      List.getElem?_append_right (by rw [levelsOf_length]), levelsOf_length, Nat.sub_self] at top
    change represented[lower.depth]? = some (coeffs.length, sparse coeffs) at top
    simp only [represented, List.getElem?_map] at top
    cases lookup : levels.val[lower.depth]? with
    | none => simp [lookup] at top
    | some level =>
      obtain ⟨k, terms⟩ := level
      have represent : k.val = coeffs.length ∧ representedTerms repr terms = sparse coeffs := by simpa [lookup] using top
      have validTerms : ValidTerms P terms := validLevels (k, terms) (List.mem_of_getElem? lookup)
      have htVal : t.val = lower.depth + 1 := ht
      by_cases quad : t = 1#usize ∧ k = 2#usize
      · obtain ⟨rfl, rfl⟩ := quad
        have lowZero : lower.depth = 0 := by
          have one : 1 = lower.depth + 1 := by simpa using htVal
          omega
        rw [lowZero, ← List.head?_eq_getElem?] at lookup
        exact add_product_quadratic_widths ops base levels repr laws lower coeffs hp lowZero
          (by simpa using represent.1.symm) terms lookup represent.2 x y out scratch hx hy hout
          validTerms validX validY validOut
      · have branch : t ≠ 1#usize ∨ k ≠ 2#usize := by
          by_cases first : t = 1#usize
          · exact Or.inr (fun second => quad ⟨first, second⟩)
          · exact Or.inl first
        have currentLookup : levels.val[t.val - 1]? = some (k, terms) := by
          simpa only [htVal, Nat.add_sub_cancel] using lookup
        apply mul_dispatch_generic ops base levels t k terms x y out scratch (by omega) branch currentLookup
        have lowerCall : ProductAt ops base levels repr P (t.val - 1) lower.width (coefficientProduct lower hp.1) := by
          have widthLt := width_lt_step hp
          simpa only [htVal, Nat.add_sub_cancel] using ih hp.1 lowerLevels (by omega)
        have termWidths : ∀ entry ∈ terms.val, entry.1.val < k.val ∧ entry.2.val.length = lower.width := by
          rintro ⟨i, coeff⟩ member
          have stored : (i.val, coeff.val.map repr) ∈ sparse coeffs := by
            rw [← represent.2]
            exact List.mem_map.mpr ⟨(i, coeff), member, rfl⟩
          refine ⟨represent.1 ▸ sparse_lt stored, ?_⟩
          have width := hp.2.2.2 _ (List.mem_of_getElem? (sparse_mem_iff.mp stored).1)
          simpa only [List.length_map] using width
        have frame := mul_generic_frame_spec ops base levels repr laws t k lower.width (coefficientProduct lower hp.1)
          lowerCall terms x y out scratch (by omega) (represent.1 ▸ hp.2.1) (width_pos hp.1) termWidths
          (by simpa only [represent.1, Tower.width] using hx) (by simpa only [represent.1, Tower.width] using hy)
          (by simpa only [represent.1, Tower.width] using hout) (hout ▸ wordBound) (hout ▸ hscratch)
          validTerms validX validY validOut
        apply spec_mono frame
        intro result ⟨size, capacity, canonical, values⟩
        refine ⟨size.trans hout, capacity, canonical, ?_⟩
        rw [values, coefficientProduct_full _ hp _ _ (by simpa using hx) (by simpa using hy), represent.1, represent.2]
        exact genericProduct_eq_add_product lower coeffs hp ⟨x.val.map repr, by simpa using hx⟩
          ⟨y.val.map repr, by simpa using hy⟩ ⟨out.val.map repr, by simpa using hout⟩

/-- The extracted fused kernel adds exactly the standalone tower product to
the arbitrary initial output. It needs only width minus one scratch slots. -/
theorem add_product_canonical (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R) {P : E → Prop}
    (laws : CanonicalArithmetic ops base repr P)
    (p : Tower R) (hp : p.Valid)
    (hlevels : (levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))).take p.depth = levelsOf p)
    (t : Usize) (ht : t.val = p.depth) (x y out scratch : Slice E)
    (hx : x.length = p.width) (hy : y.length = p.width) (hout : out.length = p.width)
    (wordBound : 2 * p.width ≤ Usize.max) (hscratch : p.width - 1 ≤ scratch.length)
    (validLevels : ValidLevels P levels.val) (validX : AllCoeffs P x.val)
    (validY : AllCoeffs P y.val) (validOut : AllCoeffs P out.val) :
    FieldTower.Tower.add_product ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out scratch ⦃ result =>
        result.1.length = p.width ∧ result.2.length = scratch.length ∧
          AllCoeffs P result.1.val ∧
          result.1.val.map repr = (p.addElement ⟨out.val.map repr, by simpa using hout⟩
            (p.multiply hp ⟨x.val.map repr, by simpa using hx⟩
              ⟨y.val.map repr, by simpa using hy⟩)).val ⦄ := by
  simpa only [coefficientProduct_full p hp (x.val.map repr) (y.val.map repr)
    (by simpa using hx) (by simpa using hy), TowerSpec.Tower.addElement] using
    mul_product_at ops base levels repr laws p hp hlevels wordBound validLevels t x y out scratch
      ht hx hy hout hscratch validX validY validOut

theorem add_product_matches_tower (ops : FieldTower.Base B E) (base : B)
    (levels : Slice (Usize × Vec (Usize × Vec E))) (repr : E → R) (laws : ArithmeticLaws ops base repr)
    (p : Tower R) (hp : p.Valid)
    (hlevels : (levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms))).take p.depth = levelsOf p)
    (t : Usize) (ht : t.val = p.depth) (x y out scratch : Slice E)
    (hx : x.length = p.width) (hy : y.length = p.width) (hout : out.length = p.width)
    (wordBound : 2 * p.width ≤ Usize.max) (hscratch : p.width - 1 ≤ scratch.length) :
    FieldTower.Tower.add_product ops ops.corecloneCloneInst ops.corecmpPartialEqInst
      base levels t x y out scratch ⦃ result =>
        result.1.length = p.width ∧ result.2.length = scratch.length ∧
          result.1.val.map repr = (p.addElement ⟨out.val.map repr, by simpa using hout⟩
            (p.multiply hp ⟨x.val.map repr, by simpa using hx⟩
              ⟨y.val.map repr, by simpa using hy⟩)).val ⦄ := by
  apply spec_mono (add_product_canonical ops base levels repr laws.canonical p hp hlevels t ht
    x y out scratch hx hy hout wordBound hscratch (by simp [ValidLevels, ValidTerms, AllCoeffs])
    (by simp [AllCoeffs]) (by simp [AllCoeffs]) (by simp [AllCoeffs]))
  rintro result ⟨size, capacity, _, values⟩
  exact ⟨size, capacity, values⟩

end FieldTowerVerification
