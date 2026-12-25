import TowerElements
import TowerConvolution
import TowerReduction

namespace TowerSpec.Tower

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

private def packCoeffs (lower : Tower R) (coeffs : List (List R))
    (h : ∀ coeff ∈ coeffs, coeff.length = lower.width) : List lower.Element :=
  coeffs.pmap (fun coeff hr => ⟨coeff, hr⟩) h

omit [Lean.Grind.CommRing R] in
private theorem packCoeffs_length (lower : Tower R) (coeffs : List (List R))
    (h : ∀ coeff ∈ coeffs, coeff.length = lower.width) : (packCoeffs lower coeffs h).length = coeffs.length :=
  List.length_pmap

omit [Lean.Grind.CommRing R] in
private theorem map_packCoeffs {A : Type u} (lower : Tower R) (coeffs : List (List R))
    (h : ∀ coeff ∈ coeffs, coeff.length = lower.width) (g : List R → A) :
    (packCoeffs lower coeffs h).map (fun coeff => g coeff.val) = coeffs.map g := by
  rw [packCoeffs, List.map_pmap]
  exact List.pmap_eq_map _

omit [Lean.Grind.CommRing R] in
private theorem flattenCoeffs_length (lower : Tower R) (coeffs : List lower.Element) :
    (coeffs.map Subtype.val).flatten.length = coeffs.length * lower.width := by
  induction coeffs with
  | nil => simp
  | cons c coeffs ih =>
    simp only [List.map_cons, List.flatten_cons, List.length_append, c.property, ih,
      List.length_cons, Nat.add_mul, Nat.one_mul]
    exact Nat.add_comm _ _

private theorem eval_flattenCoeffs (lower : Tower R) (reductionCoeffs : List (List R)) (f : RingMap R S)
    (x : Nat → S) (coeffs : List lower.Element) (h : coeffs.length = reductionCoeffs.length) :
    (Tower.step lower reductionCoeffs).eval f x (coeffs.map Subtype.val).flatten =
      TowerLaws.evalFrom (x lower.depth) 0 (coeffs.map (fun c => lower.eval f x c.val)) := by
  have uniform : ∀ block ∈ coeffs.map Subtype.val, block.length = lower.width := by
    intro block member
    obtain ⟨c, _, rfl⟩ := List.mem_map.mp member
    exact c.property
  have chunks : blocks lower.width reductionCoeffs.length (coeffs.map Subtype.val).flatten =
      coeffs.map Subtype.val := by
    simpa only [List.length_map, h] using blocks_of_flatten uniform
  simp only [eval, chunks, List.map_map, Function.comp_def]

private def splitElement (lower : Tower R) (coeffs : List (List R))
    (a : (Tower.step lower coeffs).Element) : List lower.Element :=
  packCoeffs lower (blocks lower.width coeffs.length a.val) (blocks_uniform a.property)

omit [Lean.Grind.CommRing R] in
private theorem splitElement_length (lower : Tower R) (coeffs : List (List R))
    (a : (Tower.step lower coeffs).Element) : (splitElement lower coeffs a).length = coeffs.length := by
  rw [splitElement, packCoeffs_length, blocks_length]

private def productCoeffs (lower : Tower R) (coeffs : List (List R))
    (h : (Tower.step lower coeffs).Valid) (mul : lower.Element → lower.Element → lower.Element)
    (a b : (Tower.step lower coeffs).Element) : List lower.Element :=
  let raw := convolution lower.zeroElement lower.addElement mul
    (splitElement lower coeffs a) (splitElement lower coeffs b)
  reduceHigh lower.zeroElement lower.addElement mul
    (packCoeffs lower coeffs h.2.2.2) (coeffs.length - 1) raw

private theorem productCoeffs_length (lower : Tower R) (coeffs : List (List R))
    (h : (Tower.step lower coeffs).Valid) (mul : lower.Element → lower.Element → lower.Element)
    (a b : (Tower.step lower coeffs).Element) :
    (productCoeffs lower coeffs h mul a b).length = coeffs.length := by
  unfold productCoeffs
  rw [reduceHigh_length, packCoeffs_length]
  · simpa only [packCoeffs_length] using h.2.1
  · rw [packCoeffs_length]
    exact convolution_length _ _ _ _ _ h.2.1
      (splitElement_length lower coeffs a) (splitElement_length lower coeffs b)

/-- Multiply full-width tower elements by recursively convolving and reducing the
polynomials at each step. -/
def multiply : (t : Tower R) → t.Valid → t.Element → t.Element → t.Element
  | .base, _, a, b => ⟨[a.val.headD 0 * b.val.headD 0], rfl⟩
  | .step lower coeffs, h, a, b =>
    let mul := multiply lower h.1
    let cs := productCoeffs lower coeffs h mul a b
    ⟨(cs.map Subtype.val).flatten, by
      rw [flattenCoeffs_length, productCoeffs_length, width]⟩

private theorem eval_productCoeffs (lower : Tower R) (coeffs : List (List R))
    (h : (Tower.step lower coeffs).Valid) (mul : lower.Element → lower.Element → lower.Element)
    (a b : (Tower.step lower coeffs).Element) (f : RingMap R S) (x : Nat → S)
    (hr : (Tower.step lower coeffs).Realizes f x)
    (hm : ∀ a b, lower.eval f x (mul a b).val = lower.eval f x a.val * lower.eval f x b.val) :
    TowerLaws.evalFrom (x lower.depth) 0
        ((productCoeffs lower coeffs h mul a b).map (fun c => lower.eval f x c.val)) =
      (Tower.step lower coeffs).eval f x a.val * (Tower.step lower coeffs).eval f x b.val := by
  let g : lower.Element → S := fun c => lower.eval f x c.val
  let X := x lower.depth
  let l := splitElement lower coeffs a
  let r := splitElement lower coeffs b
  let p := packCoeffs lower coeffs h.2.2.2
  let raw := convolution lower.zeroElement lower.addElement mul l r
  have convLength : raw.length = coeffs.length + (coeffs.length - 1) :=
    convolution_length _ _ _ l r h.2.1 (splitElement_length lower coeffs a)
      (splitElement_length lower coeffs b)
  have hp : p.length = coeffs.length := packCoeffs_length _ _ _
  have pWidth : 2 ≤ p.length := hp ▸ h.2.1
  have root : X ^ p.length = TowerLaws.evalFrom X 0 (p.map g) := by
    rw [hp]
    simpa only [p, g, map_packCoeffs] using hr.2
  have reduced :=
    reduceHigh_eval lower.zeroElement lower.addElement mul g X
      (eval_zeroElement lower f x) (eval_addElement lower f x) hm
      p (coeffs.length - 1) raw pWidth (hp ▸ convLength) root
  have convolved :=
    convolution_eval lower.zeroElement lower.addElement mul g X
      (eval_zeroElement lower f x) (eval_addElement lower f x) hm
      l r h.2.1 (splitElement_length lower coeffs a) (splitElement_length lower coeffs b)
  simpa only [productCoeffs, p, raw, g, X, l, r, splitElement, map_packCoeffs, eval]
    using reduced.trans convolved

theorem eval_multiply (t : Tower R) (h : t.Valid) (a b : t.Element)
    (f : RingMap R S) (x : Nat → S) (hr : t.Realizes f x) :
    t.eval f x (t.multiply h a b).val = t.eval f x a.val * t.eval f x b.val := by
  induction t with
  | base => exact f.map_mul _ _
  | step lower coeffs ih =>
    rw [multiply]
    change (Tower.step lower coeffs).eval f x
      ((productCoeffs lower coeffs h (multiply lower h.1) a b).map Subtype.val).flatten = _
    rw [eval_flattenCoeffs lower coeffs f x _ (productCoeffs_length lower coeffs h _ a b)]
    exact eval_productCoeffs lower coeffs h _ a b f x hr (fun a b => ih h.1 a b hr.1)

theorem multiply_correct (t : Tower R) (h : t.Valid) (a b : t.Element) :
    t.CorrectProduct a.val b.val (t.multiply h a b).val := by
  refine (correctProduct_iff_eval _ _ _ _).mpr ⟨h, a.property, b.property, (t.multiply h a b).property, ?_⟩
  intro S _ f x hr
  exact eval_multiply t h a b f x hr

#print axioms eval_multiply
#print axioms multiply_correct

end TowerSpec.Tower
