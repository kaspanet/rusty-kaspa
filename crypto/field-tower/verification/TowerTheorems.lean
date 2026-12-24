import TowerDescriptor
import TowerUnique

/-!
# What the Lean tower implementation guarantees

Read the definitions in TowerSpec.lean first. The functions under review are
`fromFlat`, `zeroElement`, `addElement`, `subElement` and `multiply`. Each `example` states
a guarantee about the decoded data. Lean checks the proof named after `:=`.
-/

namespace TowerSpec.Tower

universe u
variable {R : Type u}

-- A descriptor decodes to exactly the valid tower with those layers and reduction coefficients.
example (d : List (Nat × List R)) (t : Tower R) :
    fromFlat d = some t ↔ t.Valid ∧ t.toFlat = d :=
  fromFlat_eq_some_iff

variable [ringR : Lean.Grind.CommRing R] (t : Tower R)

/-! ## What lists do the operations return?

For an element `a`, `a.val` is its list of coefficients. A candidate `result`
can be any list. Read each `↔` from left to right for the guarantee and from
right to left to check that no other list qualifies.
-/

example : t.zeroElement.val = List.replicate t.width 0 := rfl

-- Addition works for every choice of generator values.
example (ht : t.Valid) (a b : t.Element) (result : List R) :
    result = (t.addElement a b).val ↔
      result.length = t.width ∧
      ∀ (V : Type u) [_ringV : Lean.Grind.CommRing V] (f : RingMap R V) (x : (index : Nat) → V),
        t.eval f x result = t.eval f x a.val + t.eval f x b.val :=
  eq_addElement_iff_eval t ht a b result

-- Subtraction works for every choice of generator values.
example (ht : t.Valid) (a b : t.Element) (result : List R) :
    result = (t.subElement a b).val ↔
      result.length = t.width ∧
      ∀ (V : Type u) [_ringV : Lean.Grind.CommRing V] (f : RingMap R V) (x : (index : Nat) → V),
        t.eval f x result = t.eval f x a.val - t.eval f x b.val :=
  eq_subElement_iff_eval t ht a b result

-- Multiplication reduces high powers using the equations required by Realizes.
example (ht : t.Valid) (a b : t.Element) (result : List R) :
    result = (t.multiply ht a b).val ↔
      result.length = t.width ∧
      ∀ (V : Type u) [_ringV : Lean.Grind.CommRing V] (f : RingMap R V) (x : (index : Nat) → V),
        t.Realizes f x → t.eval f x result = t.eval f x a.val * t.eval f x b.val :=
  eq_multiply_iff_eval t ht a b result

/-! ## Do the lists represent exactly the intended elements?

Every polynomial expression has a full-width representative. The same list
must work in every compatible target ring, including extensions of R.
-/

example (ht : t.Valid) (p : Term R t.depth) :
    ∃ a : t.Element,
      ∀ (V : Type u) [_ringV : Lean.Grind.CommRing V] (f : RingMap R V) (x : (index : Nat) → V),
        t.Realizes f x → t.eval f x a.val = p.eval f x :=
  exists_termElement t ht p

-- Agreement in all those rings forces equality coefficient by coefficient.
example (ht : t.Valid) (a b : t.Element)
    (same :
      ∀ (V : Type u) [_ringV : Lean.Grind.CommRing V] (f : RingMap R V) (x : (index : Nat) → V),
        t.Realizes f x → t.eval f x a.val = t.eval f x b.val) :
    a.val = b.val :=
  eq_of_eval_eq t ht a.property b.property same

end TowerSpec.Tower
