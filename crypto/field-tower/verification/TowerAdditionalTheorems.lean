import TowerDescriptor
import TowerUnique

/-! # Quotient representation, shortcuts and storage -/

namespace TowerSpec.Tower

universe u
variable {R S : Type u}

section Arithmetic
variable [Lean.Grind.CommRing R] (t : Tower R)

-- `encode` interprets a vector in the quotient. Each element has one such vector.
example (ht : t.Valid) (z : t.Algebra) :
    ∃ a : t.Element, t.encode a.val = z ∧ ∀ b : t.Element, t.encode b.val = z → b = a :=
  exists_unique_element t ht z

-- `CorrectProduct` requires full width and multiplication in the quotient.
example (ht : t.Valid) (a b : t.Element) :
    t.CorrectProduct a.val b.val (t.multiply ht a b).val :=
  multiply_correct t ht a b

example (ht : t.Valid) (a b : t.Element) (result : List R) :
    t.CorrectProduct a.val b.val result ↔ result = (t.multiply ht a b).val :=
  correctProduct_iff_eq_multiply t ht a b result

/-! ## Shortcuts and promotion -/

-- Multiplying every coefficient by c agrees with multiplying by [c, 0, …, 0].
example (ht : t.Valid) (c : R) (a : t.Element) :
    (t.scaleElement c a).val = (t.multiply ht (t.scalarElement ht c) a).val :=
  scalarShortcut_val_eq_multiply t ht c a

-- At the first quadratic layer, substitute X² = r₀ + r₁X directly.
example (r₀ r₁ a₀ a₁ b₀ b₁ : R) :
    (quadraticShortcut r₀ r₁ a₀ a₁ b₀ b₁).val =
      ((quadraticTower r₀ r₁).multiply (quadraticTower_valid r₀ r₁)
        (quadraticElement r₀ r₁ a₀ a₁) (quadraticElement r₀ r₁ b₀ b₁)).val :=
  quadraticShortcut_val_eq_multiply r₀ r₁ a₀ a₁ b₀ b₁

variable [Lean.Grind.CommRing S] (f : RingMap R S) (x : Nat → S)

-- Promoting an operand by padding with zeros preserves its value.
example (ht : t.Valid) (p : Tower R) (hp : p.IsPrefix t) (a : p.Element) :
    t.eval f x (a.val ++ List.replicate (t.width - p.width) 0) = p.eval f x a.val :=
  hp.eval_pad ht f x a.property

end Arithmetic

/-! ## Levels and storage -/

-- The width identifies at most one level in a valid tower.
example (t p q : Tower R) (ht : t.Valid) (hp : p.IsPrefix t) (hq : q.IsPrefix t)
    (hw : p.width = q.width) : p = q :=
  IsPrefix.eq_of_width_eq hp hq ht hw

-- Omitting zero blocks leaves the decoded reduction coefficients recoverable.
example [Zero R] [DecidableEq R] (p : Tower R) (coeffs : List (List R))
    (h : (Tower.step p coeffs).Valid) :
    ((List.range coeffs.length).map (sparseLookup p.width (sparse coeffs))).flatten = coeffs.flatten :=
  step_sparse_flatten h

end TowerSpec.Tower
