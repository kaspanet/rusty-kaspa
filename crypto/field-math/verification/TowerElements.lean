import TowerEncoding

namespace TowerSpec.Tower

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

/-- A full-width coefficient vector at a tower level. -/
abbrev Element (t : Tower R) := { xs : List R // xs.length = t.width }

def zeroElement (t : Tower R) : t.Element :=
  ⟨List.replicate t.width 0, List.length_replicate⟩

def addElement (t : Tower R) (a b : t.Element) : t.Element :=
  ⟨List.zipWith (· + ·) a.val b.val, by simp [a.property, b.property]⟩

private theorem eval_zip_add (t : Tower R) (f : RingMap R S) (x : Nat → S)
    (a b : List R) (h : a.length = b.length) :
    t.eval f x (List.zipWith (· + ·) a b) = t.eval f x a + t.eval f x b := by
  induction t generalizing a b with
  | base =>
    cases a <;> cases b <;> simp_all [eval, f.map_zero, f.map_add, Lean.Grind.Semiring.add_zero]
  | step lower rows ih =>
    let g := lower.eval f x
    let X := x lower.depth
    have sumBlocks (n i : Nat) (a b : List R) (h : a.length = b.length) :
        TowerLaws.evalFrom X i ((blocks lower.width n (List.zipWith (· + ·) a b)).map g) =
          TowerLaws.evalFrom X i ((blocks lower.width n a).map g) +
            TowerLaws.evalFrom X i ((blocks lower.width n b).map g) := by
      induction n generalizing i a b with
      | zero => simp [blocks, TowerLaws.evalFrom, Lean.Grind.Semiring.add_zero]
      | succ n stepIH =>
        simp only [blocks, List.map_cons, TowerLaws.evalFrom, List.take_zipWith, List.drop_zipWith]
        have ht : (a.take lower.width).length = (b.take lower.width).length := by
          simp [List.length_take, h]
        have hd : (a.drop lower.width).length = (b.drop lower.width).length := by
          simp [List.length_drop, h]
        have addHead : g (List.zipWith (· + ·) (a.take lower.width) (b.take lower.width)) =
            g (a.take lower.width) + g (b.take lower.width) := ih _ _ ht
        rw [addHead, stepIH _ _ _ hd]
        grind
    exact sumBlocks rows.length 0 a b h

theorem eval_addElement (t : Tower R) (f : RingMap R S) (x : Nat → S) (a b : t.Element) :
    t.eval f x (t.addElement a b).val = t.eval f x a.val + t.eval f x b.val :=
  eval_zip_add t f x a.val b.val (a.property.trans b.property.symm)

theorem eval_zeroElement (t : Tower R) (f : RingMap R S) (x : Nat → S) :
    t.eval f x t.zeroElement.val = 0 :=
  eval_zero t f x

end TowerSpec.Tower
