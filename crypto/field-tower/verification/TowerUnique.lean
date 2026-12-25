import TowerExtension
import TowerNormalForm
import TowerShortcuts
import TowerSubtraction

namespace TowerSpec

universe u

variable {R S T : Type u}
variable [Lean.Grind.CommRing R] [Lean.Grind.CommRing S] [Lean.Grind.CommRing T]

private def composeMap (j : RingMap S T) (f : RingMap R S) : RingMap R T where
  toFun r := j.toFun (f.toFun r)
  map_zero := by rw [f.map_zero, j.map_zero]
  map_one := by rw [f.map_one, j.map_one]
  map_add a b := by rw [f.map_add, j.map_add]
  map_mul a b := by rw [f.map_mul, j.map_mul]
  map_neg a := by rw [f.map_neg, j.map_neg]

private def identityMap (R : Type u) [Lean.Grind.CommRing R] : RingMap R R where
  toFun := id
  map_zero := rfl
  map_one := rfl
  map_add _ _ := rfl
  map_mul _ _ := rfl
  map_neg _ := rfl

private theorem map_pow (j : RingMap S T) (x : S) (n : Nat) :
    j.toFun (x ^ n) = (j.toFun x) ^ n := by
  induction n with
  | zero => rw [Lean.Grind.Semiring.pow_zero, Lean.Grind.Semiring.pow_zero, j.map_one]
  | succ n ih =>
    simp only [Lean.Grind.Semiring.pow_succ, j.map_mul, ih]

private theorem evalFrom_map (j : RingMap S T) (x : S) (i : Nat) (coefficients : List S) :
    TowerLaws.evalFrom (j.toFun x) i (coefficients.map j.toFun) =
      j.toFun (TowerLaws.evalFrom x i coefficients) := by
  induction coefficients generalizing i with
  | nil => exact j.map_zero.symm
  | cons a coefficients ih =>
    simp only [List.map_cons, TowerLaws.evalFrom, ih, j.map_add, j.map_mul, map_pow]

namespace Tower

private theorem eval_map (t : Tower R) (f : RingMap R S) (j : RingMap S T)
    (x : Nat → S) (y : Nat → T) (agree : ∀ i, i < t.depth → y i = j.toFun (x i))
    (xs : List R) :
    t.eval (composeMap j f) y xs = j.toFun (t.eval f x xs) := by
  induction t generalizing xs with
  | base => rfl
  | step lower coeffs ih =>
    have below : ∀ i, i < lower.depth → y i = j.toFun (x i) :=
      fun i hi => agree i (Nat.lt_trans hi (Nat.lt_succ_self lower.depth))
    change TowerLaws.evalFrom (y lower.depth) 0
      ((blocks lower.width coeffs.length xs).map (lower.eval (composeMap j f) y)) =
        j.toFun (TowerLaws.evalFrom (x lower.depth) 0
          ((blocks lower.width coeffs.length xs).map (lower.eval f x)))
    rw [agree lower.depth (Nat.lt_succ_self _), ← evalFrom_map j, List.map_map]
    congr 1
    apply List.map_congr_left
    intro block _
    exact ih below block

private theorem eval_coeffs_map (t : Tower R) (f : RingMap R S) (j : RingMap S T)
    (x : Nat → S) (y : Nat → T) (agree : ∀ i, i < t.depth → y i = j.toFun (x i))
    (coeffs : List (List R)) :
    coeffs.map (t.eval (composeMap j f) y) = (coeffs.map (t.eval f x)).map j.toFun := by
  rw [List.map_map]
  apply List.map_congr_left
  intro coeff _
  exact eval_map t f j x y agree coeff

private theorem realizes_map (t : Tower R) (f : RingMap R S) (j : RingMap S T)
    (x : Nat → S) (y : Nat → T) (agree : ∀ i, i < t.depth → y i = j.toFun (x i))
    (h : t.Realizes f x) : t.Realizes (composeMap j f) y := by
  induction t with
  | base => trivial
  | step lower coeffs ih =>
    have below : ∀ i, i < lower.depth → y i = j.toFun (x i) :=
      fun i hi => agree i (Nat.lt_trans hi (Nat.lt_succ_self lower.depth))
    refine ⟨ih below h.1, ?_⟩
    change (y lower.depth) ^ coeffs.length =
      TowerLaws.evalFrom (y lower.depth) 0 (coeffs.map (lower.eval (composeMap j f) y))
    rw [eval_coeffs_map lower f j x y below, agree lower.depth (Nat.lt_succ_self _), evalFrom_map,
      ← map_pow]
    exact congrArg j.toFun h.2

private theorem separate_blocks
    (lower : Tower R) (coeffs : List (List R)) (degree : 2 ≤ coeffs.length) (xs ys : List R)
    (same : ∀ (V : Type u) [Lean.Grind.CommRing V] (g : RingMap R V) (v : Nat → V),
      (Tower.step lower coeffs).Realizes g v →
        (Tower.step lower coeffs).eval g v xs = (Tower.step lower coeffs).eval g v ys)
    (f : RingMap R S) (x : Nat → S) (h : lower.Realizes f x) :
    (blocks lower.width coeffs.length xs).map (lower.eval f x) =
      (blocks lower.width coeffs.length ys).map (lower.eval f x) := by
  let coefficients := coeffs.map (lower.eval f x)
  obtain ⟨V, instV, j, root, relation, separate⟩ :=
    monicExtensions S coefficients (by simpa [coefficients] using degree)
  letI := instV
  let extended : Nat → V := fun i => if i = lower.depth then root else j.toFun (x i)
  have below : ∀ i, i < lower.depth → extended i = j.toFun (x i) := by
    intro i hi
    simp [extended, Nat.ne_of_lt hi]
  have atRoot : extended lower.depth = root := by simp [extended]
  have model : (Tower.step lower coeffs).Realizes (composeMap j f) extended := by
    refine ⟨realizes_map lower f j x extended below h, ?_⟩
    change (extended lower.depth) ^ coeffs.length =
      TowerLaws.evalFrom (extended lower.depth) 0 (coeffs.map (lower.eval (composeMap j f) extended))
    rw [atRoot, eval_coeffs_map lower f j x extended below]
    simpa only [coefficients, List.length_map] using relation
  have lifted := same V (composeMap j f) extended model
  change TowerLaws.evalFrom (extended lower.depth) 0
      ((blocks lower.width coeffs.length xs).map (lower.eval (composeMap j f) extended)) =
    TowerLaws.evalFrom (extended lower.depth) 0
      ((blocks lower.width coeffs.length ys).map (lower.eval (composeMap j f) extended)) at lifted
  rw [atRoot, eval_coeffs_map lower f j x extended below, eval_coeffs_map lower f j x extended below]
    at lifted
  apply separate _ _ (by simp [coefficients, blocks_length]) (by simp [coefficients, blocks_length])
  exact lifted

/-- Full-width coefficient vectors are distinguished by the realizing models. -/
theorem eq_of_eval_eq
    (t : Tower R) (ht : t.Valid) {xs ys : List R}
    (hxs : xs.length = t.width) (hys : ys.length = t.width)
    (same : ∀ (V : Type u) [Lean.Grind.CommRing V] (f : RingMap R V) (x : Nat → V),
      t.Realizes f x → t.eval f x xs = t.eval f x ys) : xs = ys := by
  induction t generalizing xs ys with
  | base =>
    obtain ⟨a, rfl⟩ := List.length_eq_one_iff.mp hxs
    obtain ⟨b, rfl⟩ := List.length_eq_one_iff.mp hys
    exact congrArg (fun c => [c]) (same R (identityMap R) (fun _ => 0) True.intro)
  | step lower coeffs ih =>
    have hx : xs.length = coeffs.length * lower.width := hxs
    have hy : ys.length = coeffs.length * lower.width := hys
    have equalBlocks : blocks lower.width coeffs.length xs = blocks lower.width coeffs.length ys := by
      apply List.ext_getElem (by simp only [blocks_length])
      intro i ix iy
      apply ih ht.1
      · exact blocks_uniform hx _ (List.getElem_mem ix)
      · exact blocks_uniform hy _ (List.getElem_mem iy)
      · intro V _ f x model
        have equalCoefficients := separate_blocks lower coeffs ht.2.1 xs ys same f x model
        have atIndex := congrArg (fun l : List V => l[i]?) equalCoefficients
        simpa only [List.getElem?_map, List.getElem?_eq_getElem ix,
          List.getElem?_eq_getElem iy, Option.map_some, Option.some.injEq] using atIndex
    simpa only [blocks_flatten hx, blocks_flatten hy] using congrArg List.flatten equalBlocks

theorem encode_injective
    (t : Tower R) (ht : t.Valid) {xs ys : List R}
    (hxs : xs.length = t.width) (hys : ys.length = t.width)
    (same : t.encode xs = t.encode ys) : xs = ys := by
  apply eq_of_eval_eq t ht hxs hys
  intro V _ f x model
  simpa only [eval_encode] using congrArg (Algebra.eval f x model) same

theorem exists_unique_element
    (t : Tower R) (ht : t.Valid) (a : t.Algebra) :
    ∃ v : t.Element, t.encode v.val = a ∧ ∀ w : t.Element, t.encode w.val = a → w = v := by
  obtain ⟨v, hv⟩ := exists_element t ht a
  refine ⟨v, hv, ?_⟩
  intro w hw
  apply Subtype.ext
  exact encode_injective t ht w.property v.property (hw.trans hv.symm)

theorem correctProduct_result_eq
    {t : Tower R} {lhs rhs a b : List R}
    (ha : t.CorrectProduct lhs rhs a) (hb : t.CorrectProduct lhs rhs b) : a = b :=
  encode_injective t ha.1 ha.2.2.2.1 hb.2.2.2.1
    (ha.2.2.2.2.trans hb.2.2.2.2.symm)

/-- Multiplication computes the unique full-width list satisfying the product relation. -/
theorem correctProduct_iff_eq_multiply
    (t : Tower R) (ht : t.Valid) (a b : t.Element) (result : List R) :
    t.CorrectProduct a.val b.val result ↔ result = (t.multiply ht a b).val := by
  constructor
  · intro hr
    exact correctProduct_result_eq hr (multiply_correct t ht a b)
  · rintro rfl
    exact multiply_correct t ht a b

/-- A candidate list is exactly the sum iff it has the right width and evaluates
to the sum at every assignment of the generators. Addition uses no reduction. -/
theorem eq_addElement_iff_eval (t : Tower R) (ht : t.Valid) (a b : t.Element) (result : List R) :
    result = (t.addElement a b).val ↔
      result.length = t.width ∧
      ∀ (V : Type u) [Lean.Grind.CommRing V] (f : RingMap R V) (x : Nat → V),
        t.eval f x result = t.eval f x a.val + t.eval f x b.val := by
  constructor
  · rintro rfl
    exact ⟨(t.addElement a b).property, fun _ _ f x => eval_addElement t f x a b⟩
  · rintro ⟨width, sum⟩
    apply eq_of_eval_eq t ht width (t.addElement a b).property
    intro V _ f x _
    exact (sum V f x).trans (eval_addElement t f x a b).symm

/-- A candidate list is exactly the difference iff it has the right width and evaluates
to the difference at every assignment of the generators. Subtraction uses no reduction. -/
theorem eq_subElement_iff_eval (t : Tower R) (ht : t.Valid) (a b : t.Element) (result : List R) :
    result = (t.subElement a b).val ↔
      result.length = t.width ∧
      ∀ (V : Type u) [Lean.Grind.CommRing V] (f : RingMap R V) (x : Nat → V),
        t.eval f x result = t.eval f x a.val - t.eval f x b.val := by
  constructor
  · rintro rfl
    exact ⟨(t.subElement a b).property, fun _ _ f x => eval_subElement t f x a b⟩
  · rintro ⟨width, difference⟩
    apply eq_of_eval_eq t ht width (t.subElement a b).property
    intro V _ f x _
    exact (difference V f x).trans (eval_subElement t f x a b).symm

/-- A candidate list is exactly the product iff it has the right width and
evaluates to the product in every ring satisfying the tower relations. -/
theorem eq_multiply_iff_eval (t : Tower R) (ht : t.Valid) (a b : t.Element) (result : List R) :
    result = (t.multiply ht a b).val ↔
      result.length = t.width ∧
      ∀ (V : Type u) [Lean.Grind.CommRing V] (f : RingMap R V) (x : Nat → V),
        t.Realizes f x → t.eval f x result = t.eval f x a.val * t.eval f x b.val := by
  rw [← correctProduct_iff_eq_multiply, correctProduct_iff_eval]
  simp only [ht, a.property, b.property, true_and]

theorem scalarShortcut_val_eq_multiply
    (t : Tower R) (ht : t.Valid) (c : R) (a : t.Element) :
    (t.scaleElement c a).val = (t.multiply ht (t.scalarElement ht c) a).val :=
  (correctProduct_iff_eq_multiply t ht (t.scalarElement ht c) a _).mp
    (scalarShortcut_correct t ht c a)

theorem quadraticShortcut_val_eq_multiply
    (r₀ r₁ a₀ a₁ b₀ b₁ : R) :
    (quadraticShortcut r₀ r₁ a₀ a₁ b₀ b₁).val =
      ((quadraticTower r₀ r₁).multiply (quadraticTower_valid r₀ r₁)
        (quadraticElement r₀ r₁ a₀ a₁) (quadraticElement r₀ r₁ b₀ b₁)).val :=
  (correctProduct_iff_eq_multiply
    (quadraticTower r₀ r₁) (quadraticTower_valid r₀ r₁)
    (quadraticElement r₀ r₁ a₀ a₁) (quadraticElement r₀ r₁ b₀ b₁) _).mp
      (quadraticShortcut_correct r₀ r₁ a₀ a₁ b₀ b₁)

#print axioms eq_of_eval_eq
#print axioms encode_injective
#print axioms exists_unique_element
#print axioms correctProduct_result_eq
#print axioms correctProduct_iff_eq_multiply
#print axioms eq_addElement_iff_eval
#print axioms eq_subElement_iff_eval
#print axioms eq_multiply_iff_eval
#print axioms scalarShortcut_val_eq_multiply
#print axioms quadraticShortcut_val_eq_multiply

end Tower
end TowerSpec
