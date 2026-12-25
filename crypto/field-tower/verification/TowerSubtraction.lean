import TowerElements

namespace TowerSpec.Tower

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

def subElement (t : Tower R) (a b : t.Element) : t.Element :=
  ⟨List.zipWith (· - ·) a.val b.val, by simp [a.property, b.property]⟩

private theorem zip_sub_add (a b : List R) (h : a.length = b.length) :
    List.zipWith (· + ·) (List.zipWith (· - ·) a b) b = a := by
  induction a generalizing b with
  | nil => simp
  | cons a as ih =>
    cases b with
    | nil => simp at h
    | cons b bs =>
      have htail : as.length = bs.length := by simpa using h
      have head : (a - b) + b = a := by grind
      simp only [List.zipWith_cons_cons, head, ih bs htail]

theorem eval_subElement (t : Tower R) (f : RingMap R S) (x : Nat → S) (a b : t.Element) :
    t.eval f x (t.subElement a b).val = t.eval f x a.val - t.eval f x b.val := by
  have hadd := t.eval_addElement f x (t.subElement a b) b
  change t.eval f x (List.zipWith (· + ·) (List.zipWith (· - ·) a.val b.val) b.val) =
    t.eval f x (t.subElement a b).val + t.eval f x b.val at hadd
  rw [zip_sub_add a.val b.val (a.property.trans b.property.symm)] at hadd
  grind

end TowerSpec.Tower
