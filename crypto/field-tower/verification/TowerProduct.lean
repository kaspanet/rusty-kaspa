import TowerElements
import TowerConvolution
import TowerReduction

namespace TowerSpec.Tower

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

private def packRows (lower : Tower R) (rows : List (List R))
    (h : ∀ row ∈ rows, row.length = lower.width) : List lower.Element :=
  rows.pmap (fun row hr => ⟨row, hr⟩) h

omit [Lean.Grind.CommRing R] in
private theorem packRows_length (lower : Tower R) (rows : List (List R))
    (h : ∀ row ∈ rows, row.length = lower.width) : (packRows lower rows h).length = rows.length :=
  List.length_pmap

omit [Lean.Grind.CommRing R] in
private theorem map_packRows {A : Type u} (lower : Tower R) (rows : List (List R))
    (h : ∀ row ∈ rows, row.length = lower.width) (g : List R → A) :
    (packRows lower rows h).map (fun row => g row.val) = rows.map g := by
  rw [packRows, List.map_pmap]
  exact List.pmap_eq_map _

omit [Lean.Grind.CommRing R] in
private theorem flattenRows_length (lower : Tower R) (coeffs : List lower.Element) :
    (coeffs.map Subtype.val).flatten.length = coeffs.length * lower.width := by
  induction coeffs with
  | nil => simp
  | cons c coeffs ih =>
    simp only [List.map_cons, List.flatten_cons, List.length_append, c.property, ih,
      List.length_cons, Nat.add_mul, Nat.one_mul]
    exact Nat.add_comm _ _

private theorem eval_flattenRows (lower : Tower R) (rows : List (List R)) (f : RingMap R S)
    (x : Nat → S) (coeffs : List lower.Element) (h : coeffs.length = rows.length) :
    (Tower.step lower rows).eval f x (coeffs.map Subtype.val).flatten =
      TowerLaws.evalFrom (x lower.depth) 0 (coeffs.map (fun c => lower.eval f x c.val)) := by
  have uniform : ∀ row ∈ coeffs.map Subtype.val, row.length = lower.width := by
    intro row member
    obtain ⟨c, _, rfl⟩ := List.mem_map.mp member
    exact c.property
  have chunks : blocks lower.width rows.length (coeffs.map Subtype.val).flatten =
      coeffs.map Subtype.val := by
    simpa only [List.length_map, h] using blocks_of_rows uniform
  simp only [eval, chunks, List.map_map, Function.comp_def]

private def splitElement (lower : Tower R) (rows : List (List R))
    (a : (Tower.step lower rows).Element) : List lower.Element :=
  packRows lower (blocks lower.width rows.length a.val) (blocks_uniform a.property)

omit [Lean.Grind.CommRing R] in
private theorem splitElement_length (lower : Tower R) (rows : List (List R))
    (a : (Tower.step lower rows).Element) : (splitElement lower rows a).length = rows.length := by
  rw [splitElement, packRows_length, blocks_length]

private def productRows (lower : Tower R) (rows : List (List R))
    (h : (Tower.step lower rows).Valid) (mul : lower.Element → lower.Element → lower.Element)
    (a b : (Tower.step lower rows).Element) : List lower.Element :=
  let raw := convolution lower.zeroElement lower.addElement mul
    (splitElement lower rows a) (splitElement lower rows b)
  reduceHigh lower.zeroElement lower.addElement mul
    (packRows lower rows h.2.2.2) (rows.length - 1) raw

private theorem productRows_length (lower : Tower R) (rows : List (List R))
    (h : (Tower.step lower rows).Valid) (mul : lower.Element → lower.Element → lower.Element)
    (a b : (Tower.step lower rows).Element) :
    (productRows lower rows h mul a b).length = rows.length := by
  unfold productRows
  rw [reduceHigh_length, packRows_length]
  · simpa only [packRows_length] using h.2.1
  · rw [packRows_length]
    exact convolution_length _ _ _ _ _ h.2.1
      (splitElement_length lower rows a) (splitElement_length lower rows b)

/-- Multiply full-width tower elements by recursively convolving and reducing the
polynomials at each step. -/
def multiply : (t : Tower R) → t.Valid → t.Element → t.Element → t.Element
  | .base, _, a, b => ⟨[a.val.headD 0 * b.val.headD 0], rfl⟩
  | .step lower rows, h, a, b =>
    let mul := multiply lower h.1
    let cs := productRows lower rows h mul a b
    ⟨(cs.map Subtype.val).flatten, by
      rw [flattenRows_length, productRows_length, width]⟩

private theorem eval_productRows (lower : Tower R) (rows : List (List R))
    (h : (Tower.step lower rows).Valid) (mul : lower.Element → lower.Element → lower.Element)
    (a b : (Tower.step lower rows).Element) (f : RingMap R S) (x : Nat → S)
    (hr : (Tower.step lower rows).Realizes f x)
    (hm : ∀ a b, lower.eval f x (mul a b).val = lower.eval f x a.val * lower.eval f x b.val) :
    TowerLaws.evalFrom (x lower.depth) 0
        ((productRows lower rows h mul a b).map (fun c => lower.eval f x c.val)) =
      (Tower.step lower rows).eval f x a.val * (Tower.step lower rows).eval f x b.val := by
  let g : lower.Element → S := fun c => lower.eval f x c.val
  let X := x lower.depth
  let l := splitElement lower rows a
  let r := splitElement lower rows b
  let p := packRows lower rows h.2.2.2
  let raw := convolution lower.zeroElement lower.addElement mul l r
  have convLength : raw.length = rows.length + (rows.length - 1) :=
    convolution_length _ _ _ l r h.2.1 (splitElement_length lower rows a)
      (splitElement_length lower rows b)
  have hp : p.length = rows.length := packRows_length _ _ _
  have pWidth : 2 ≤ p.length := hp ▸ h.2.1
  have root : X ^ p.length = TowerLaws.evalFrom X 0 (p.map g) := by
    rw [hp]
    simpa only [p, g, map_packRows] using hr.2
  have reduced :=
    reduceHigh_eval lower.zeroElement lower.addElement mul g X
      (eval_zeroElement lower f x) (eval_addElement lower f x) hm
      p (rows.length - 1) raw pWidth (hp ▸ convLength) root
  have convolved :=
    convolution_eval lower.zeroElement lower.addElement mul g X
      (eval_zeroElement lower f x) (eval_addElement lower f x) hm
      l r h.2.1 (splitElement_length lower rows a) (splitElement_length lower rows b)
  simpa only [productRows, p, raw, g, X, l, r, splitElement, map_packRows, eval]
    using reduced.trans convolved

theorem eval_multiply (t : Tower R) (h : t.Valid) (a b : t.Element)
    (f : RingMap R S) (x : Nat → S) (hr : t.Realizes f x) :
    t.eval f x (t.multiply h a b).val = t.eval f x a.val * t.eval f x b.val := by
  induction t with
  | base => exact f.map_mul _ _
  | step lower rows ih =>
    rw [multiply]
    change (Tower.step lower rows).eval f x
      ((productRows lower rows h (multiply lower h.1) a b).map Subtype.val).flatten = _
    rw [eval_flattenRows lower rows f x _ (productRows_length lower rows h _ a b)]
    exact eval_productRows lower rows h _ a b f x hr (fun a b => ih h.1 a b hr.1)

theorem multiply_correct (t : Tower R) (h : t.Valid) (a b : t.Element) :
    t.CorrectProduct a.val b.val (t.multiply h a b).val := by
  refine (correctProduct_iff_eval _ _ _ _).mpr ⟨h, a.property, b.property, (t.multiply h a b).property, ?_⟩
  intro S _ f x hr
  exact eval_multiply t h a b f x hr

#print axioms eval_multiply
#print axioms multiply_correct

end TowerSpec.Tower
