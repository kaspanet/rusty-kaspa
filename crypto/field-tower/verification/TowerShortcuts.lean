import TowerProduct

namespace TowerSpec.Tower

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

omit [Lean.Grind.CommRing R] in
private theorem base_prefix (t : Tower R) : (Tower.base : Tower R).IsPrefix t := by
  induction t with
  | base => exact .refl
  | step _ _ ih => exact .step ih

omit [Lean.Grind.CommRing R] in
private theorem blocks_map (g : R → R) (w n : Nat) (xs : List R) :
    blocks w n (xs.map g) = (blocks w n xs).map (List.map g) := by
  induction n generalizing xs with
  | zero => rfl
  | succ n ih => simp only [blocks, List.map_cons, ← List.map_take, ← List.map_drop, ih]

private theorem evalFrom_scale {A : Type u} (g : A → S) (X c : S) (i : Nat) (xs : List A) :
    TowerLaws.evalFrom X i (xs.map (fun a => g a * c)) =
      TowerLaws.evalFrom X i (xs.map g) * c := by
  induction xs generalizing i with
  | nil => simp [TowerLaws.evalFrom, Lean.Grind.Semiring.zero_mul]
  | cons a xs ih =>
    simp only [List.map_cons, TowerLaws.evalFrom, ih]
    grind

private theorem eval_scale (t : Tower R) (f : RingMap R S) (x : Nat → S) (c : R) (a : List R) :
    t.eval f x (a.map (fun r => r * c)) = t.eval f x a * f.toFun c := by
  induction t generalizing a with
  | base =>
    cases a <;> simp [eval, f.map_zero, f.map_mul, Lean.Grind.Semiring.zero_mul]
  | step lower coeffs ih =>
    simp only [eval, blocks_map, List.map_map]
    change TowerLaws.evalFrom (x lower.depth) 0
      ((blocks lower.width coeffs.length a).map (fun block => lower.eval f x (block.map (· * c)))) = _
    simp only [ih]
    exact evalFrom_scale (lower.eval f x) (x lower.depth) (f.toFun c) 0 _

/-- Embed a base scalar by padding the higher coefficients with zero. -/
def scalarElement (t : Tower R) (h : t.Valid) (c : R) : t.Element :=
  ⟨[c] ++ List.replicate (t.width - 1) 0, by
    have hw := width_pos h
    simp only [List.length_append, List.length_cons, List.length_nil, List.length_replicate]
    omega⟩

def scaleElement (t : Tower R) (c : R) (a : t.Element) : t.Element :=
  ⟨a.val.map (fun r => r * c), by simp [a.property]⟩

theorem scalarShortcut_correct (t : Tower R) (h : t.Valid) (c : R) (a : t.Element) :
    t.CorrectProduct (t.scalarElement h c).val a.val (t.scaleElement c a).val := by
  refine (correctProduct_iff_eval _ _ _ _).mpr
    ⟨h, (t.scalarElement h c).property, a.property, (t.scaleElement c a).property, ?_⟩
  intro T _ f x hr
  have scalar : t.eval f x (t.scalarElement h c).val = f.toFun c :=
    (base_prefix t).eval_pad h f x (xs := [c]) rfl
  rw [scalar]
  exact (eval_scale t f x c a.val).trans (Lean.Grind.CommSemiring.mul_comm _ _)

private theorem encode_eq_multiply {t : Tower R} (h : t.Valid) (a b result : t.Element)
    (hp : t.CorrectProduct a.val b.val result.val) :
    t.encode result.val = t.encode (t.multiply h a b).val := by
  obtain ⟨_, _, _, _, hp⟩ := hp
  obtain ⟨_, _, _, _, hg⟩ := multiply_correct t h a b
  exact hp.trans hg.symm

theorem scalarShortcut_eq_multiply (t : Tower R) (h : t.Valid) (c : R) (a : t.Element) :
    t.encode (t.scaleElement c a).val = t.encode (t.multiply h (t.scalarElement h c) a).val :=
  encode_eq_multiply h _ _ _ (scalarShortcut_correct t h c a)

/-- Quotient by the first quadratic relation X² = r₀ + r₁ X. -/
def quadraticTower (r₀ r₁ : R) : Tower R := .step .base [[r₀], [r₁]]

omit [Lean.Grind.CommRing R] in
theorem quadraticTower_valid (r₀ r₁ : R) : (quadraticTower r₀ r₁).Valid := by
  simp [quadraticTower, Valid, width]

def quadraticElement (r₀ r₁ a₀ a₁ : R) : (quadraticTower r₀ r₁).Element :=
  ⟨[a₀, a₁], rfl⟩

def quadraticShortcut (r₀ r₁ a₀ a₁ b₀ b₁ : R) : (quadraticTower r₀ r₁).Element :=
  let high := a₁ * b₁
  quadraticElement r₀ r₁ (a₀ * b₀ + r₀ * high) (a₀ * b₁ + a₁ * b₀ + r₁ * high)

private theorem eval_quadratic (r₀ r₁ a₀ a₁ : R) (f : RingMap R S) (x : Nat → S) :
    (quadraticTower r₀ r₁).eval f x [a₀, a₁] = f.toFun a₀ + f.toFun a₁ * x 0 := by
  change TowerLaws.evalFrom (x 0) 0 [f.toFun a₀, f.toFun a₁] = _
  simp only [TowerLaws.evalFrom]
  grind

theorem quadraticShortcut_correct (r₀ r₁ a₀ a₁ b₀ b₁ : R) :
    (quadraticTower r₀ r₁).CorrectProduct [a₀, a₁] [b₀, b₁]
      (quadraticShortcut r₀ r₁ a₀ a₁ b₀ b₁).val := by
  refine (correctProduct_iff_eval ..).mpr ⟨quadraticTower_valid r₀ r₁, rfl, rfl, rfl, ?_⟩
  intro T _ f x hr
  have rel := hr.2
  change (x 0) ^ 2 = TowerLaws.evalFrom (x 0) 0 [f.toFun r₀, f.toFun r₁] at rel
  have root : x 0 * x 0 = (some (f.toFun r₀)).getD 0 + (some (f.toFun r₁)).getD 0 * x 0 := by
    simp only [TowerLaws.evalFrom] at rel
    simp only [Option.getD_some]
    grind
  have h :=
    TowerLaws.quadraticAtRoot (f.toFun a₀) (f.toFun a₁) (f.toFun b₀) (f.toFun b₁) (x 0)
      (some (f.toFun r₀)) (some (f.toFun r₁)) root
  simp only [TowerLaws.addReduction] at h
  simp only [quadraticShortcut, quadraticElement, eval_quadratic, f.map_add, f.map_mul]
  exact h.symm

theorem quadraticShortcut_eq_multiply (r₀ r₁ a₀ a₁ b₀ b₁ : R) :
    (quadraticTower r₀ r₁).encode (quadraticShortcut r₀ r₁ a₀ a₁ b₀ b₁).val =
      (quadraticTower r₀ r₁).encode
        ((quadraticTower r₀ r₁).multiply (quadraticTower_valid r₀ r₁)
          (quadraticElement r₀ r₁ a₀ a₁) (quadraticElement r₀ r₁ b₀ b₁)).val :=
  encode_eq_multiply (quadraticTower_valid r₀ r₁) _ _ _
    (quadraticShortcut_correct r₀ r₁ a₀ a₁ b₀ b₁)

private theorem mod17_valid : mod17Example.Valid := by
  simp [mod17Example, Valid, width]

theorem mod17_multiply :
    (mod17Example.multiply mod17_valid ⟨[0, 0, 0, 1], rfl⟩ ⟨[0, 0, 0, 1], rfl⟩).val =
      [3, 3, 0, 0] := by decide

#print axioms scalarShortcut_eq_multiply
#print axioms quadraticShortcut_eq_multiply
#print axioms mod17_multiply

end TowerSpec.Tower
