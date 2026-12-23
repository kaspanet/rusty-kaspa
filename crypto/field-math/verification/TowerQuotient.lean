import TowerModel

namespace TowerSpec

universe u

/-- Polynomial expressions whose generators are bounded by the tower depth. -/
inductive Term (R : Type u) (depth : Nat) where
  | const (value : R)
  | gen (index : Fin depth)
  | add (left right : Term R depth)
  | mul (left right : Term R depth)
  | neg (term : Term R depth)

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

def Term.eval {depth : Nat} (f : RingMap R S) (x : Nat → S) : Term R depth → S
  | .const value => f.toFun value
  | .gen index => x index.val
  | .add left right => left.eval f x + right.eval f x
  | .mul left right => left.eval f x * right.eval f x
  | .neg term => -(term.eval f x)

namespace Tower

/-- Equality in every commutative ring model satisfying the tower relations. -/
def semanticSetoid (t : Tower R) : Setoid (Term R t.depth) where
  r a b := ∀ (T : Type u) [Lean.Grind.CommRing T] (f : RingMap R T) (x : Nat → T),
    t.Realizes f x → a.eval f x = b.eval f x
  iseqv := {
    refl := fun _ _ _ _ _ _ => rfl
    symm := fun h _ _ f x hx => (h _ f x hx).symm
    trans := fun h₁ h₂ _ _ f x hx => (h₁ _ f x hx).trans (h₂ _ f x hx)
  }

/-- The quotient of expressions by equality in all models of the tower. -/
def Algebra (t : Tower R) := Quotient t.semanticSetoid

namespace Algebra

variable {t : Tower R}

def ofTerm (a : Term R t.depth) : t.Algebra := Quotient.mk t.semanticSetoid a

def add (a b : t.Algebra) : t.Algebra :=
  Quotient.liftOn₂ a b (fun left right => ofTerm (.add left right)) (by
    intro a b a' b' ha hb
    apply Quotient.sound
    intro T _ f x h
    change a.eval f x + b.eval f x = a'.eval f x + b'.eval f x
    rw [ha T f x h, hb T f x h])

def mul (a b : t.Algebra) : t.Algebra :=
  Quotient.liftOn₂ a b (fun left right => ofTerm (.mul left right)) (by
    intro a b a' b' ha hb
    apply Quotient.sound
    intro T _ f x h
    change a.eval f x * b.eval f x = a'.eval f x * b'.eval f x
    rw [ha T f x h, hb T f x h])

def neg (a : t.Algebra) : t.Algebra :=
  Quotient.liftOn a (fun term => ofTerm (.neg term)) (by
    intro a b h
    apply Quotient.sound
    intro T _ f x hx
    change -(a.eval f x) = -(b.eval f x)
    rw [h T f x hx])

/-- Evaluation at a model factors through the quotient. -/
def eval (f : RingMap R S) (x : Nat → S) (h : t.Realizes f x) (a : t.Algebra) : S :=
  Quotient.liftOn a (Term.eval f x) (fun _ _ hab => hab S f x h)

@[simp] theorem eval_ofTerm (f : RingMap R S) (x : Nat → S) (h : t.Realizes f x)
    (a : Term R t.depth) : eval f x h (ofTerm a) = a.eval f x := rfl

theorem eval_add (f : RingMap R S) (x : Nat → S) (h : t.Realizes f x) (a b : t.Algebra) :
    eval f x h (add a b) = eval f x h a + eval f x h b :=
  Quotient.ind₂ (fun _ _ => rfl) a b

theorem eval_mul (f : RingMap R S) (x : Nat → S) (h : t.Realizes f x) (a b : t.Algebra) :
    eval f x h (mul a b) = eval f x h a * eval f x h b :=
  Quotient.ind₂ (fun _ _ => rfl) a b

theorem eval_neg (f : RingMap R S) (x : Nat → S) (h : t.Realizes f x) (a : t.Algebra) :
    eval f x h (neg a) = -(eval f x h a) := by
  induction a using Quotient.inductionOn with
  | _ a => rfl

theorem eq_of_eval_eq {a b : t.Algebra}
    (h : ∀ (T : Type u) [Lean.Grind.CommRing T] (f : RingMap R T) (x : Nat → T)
      (hx : t.Realizes f x), eval f x hx a = eval f x hx b) : a = b := by
  induction a, b using Quotient.ind₂ with
  | h a b => exact Quotient.sound h

theorem mul_add (a b c : t.Algebra) : mul a (add b c) = add (mul a b) (mul a c) := by
  apply eq_of_eval_eq
  intro T _ f x h
  simp only [eval_add, eval_mul]
  exact Lean.Grind.Semiring.left_distrib _ _ _

end Algebra
end Tower
end TowerSpec
