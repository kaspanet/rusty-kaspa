import TowerProduct

namespace TowerSpec.Tower

universe u

variable {R S : Type u} [Lean.Grind.CommRing R] [Lean.Grind.CommRing S]

omit [Lean.Grind.CommRing R] in
private theorem basePrefix (t : Tower R) : (Tower.base : Tower R).IsPrefix t := by
  induction t with
  | base => exact .refl
  | step lower coeffs ih => exact .step ih

private def padElement {p t : Tower R} (h : p.IsPrefix t) (ht : t.Valid) (v : p.Element) :
    t.Element :=
  ⟨v.val ++ List.replicate (t.width - p.width) 0, by
    rw [List.length_append, List.length_replicate, v.property]
    exact Nat.add_sub_of_le (h.width_le ht)⟩

private theorem eval_padElement {p t : Tower R} (h : p.IsPrefix t) (ht : t.Valid)
    (v : p.Element) (f : RingMap R S) (x : Nat → S) :
    t.eval f x (padElement h ht v).val = p.eval f x v.val :=
  h.eval_pad ht f x v.property

private def constElement (t : Tower R) (ht : t.Valid) (c : R) : t.Element :=
  padElement (basePrefix t) ht ⟨[c], rfl⟩

private theorem eval_constElement (t : Tower R) (ht : t.Valid) (c : R)
    (f : RingMap R S) (x : Nat → S) :
    t.eval f x (constElement t ht c).val = f.toFun c := by
  rw [constElement, eval_padElement]
  rfl

private theorem length_flatten_blocks {A : Type u} {width : Nat} {chunks : List (List A)}
    (h : ∀ block ∈ chunks, block.length = width) : chunks.flatten.length = chunks.length * width := by
  induction chunks with
  | nil => simp
  | cons block chunks ih =>
    rw [List.flatten_cons, List.length_append, List.length_cons, Nat.succ_mul,
      h block (List.mem_cons_self ..), ih (fun r member => h r (List.mem_cons_of_mem block member)),
      Nat.add_comm]

private theorem evalFrom_zeros (X : S) (start count : Nat) :
    TowerLaws.evalFrom X start (List.replicate count 0) = 0 := by
  induction count generalizing start with
  | zero => rfl
  | succ count ih =>
    simp only [List.replicate_succ, TowerLaws.evalFrom, ih,
      Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero]

private theorem exists_topGenerator (lower : Tower R) (coeffs : List (List R))
    (ht : (Tower.step lower coeffs).Valid) :
    ∃ v : (Tower.step lower coeffs).Element,
      ∀ (T : Type u) [Lean.Grind.CommRing T] (f : RingMap R T) (x : Nat → T),
        (Tower.step lower coeffs).eval f x v.val = x lower.depth := by
  let lowZero := lower.zeroElement
  let lowOne := constElement lower ht.1 1
  let generatorCoeffs :=
    lowZero.val :: lowOne.val :: List.replicate (coeffs.length - 2) lowZero.val
  have count : generatorCoeffs.length = coeffs.length := by
    have degree := ht.2.1
    simp only [generatorCoeffs, List.length_cons, List.length_replicate]
    omega
  have eachWidth : ∀ coeff ∈ generatorCoeffs, coeff.length = lower.width := by
    intro coeff member
    simp only [generatorCoeffs, List.mem_cons, List.mem_replicate] at member
    rcases member with rfl | rfl | ⟨_, rfl⟩
    · exact lowZero.property
    · exact lowOne.property
    · exact lowZero.property
  have len : generatorCoeffs.flatten.length = (Tower.step lower coeffs).width := by
    rw [length_flatten_blocks eachWidth, count, width]
  have split := blocks_of_flatten eachWidth
  rw [count] at split
  refine ⟨⟨generatorCoeffs.flatten, len⟩, ?_⟩
  intro T _ f x
  change TowerLaws.evalFrom (x lower.depth) 0
    ((blocks lower.width coeffs.length generatorCoeffs.flatten).map (fun r => lower.eval f x r)) =
      x lower.depth
  rw [split]
  simp only [generatorCoeffs, List.map_cons, List.map_replicate, lowZero, lowOne,
    eval_zeroElement, eval_constElement, f.map_one, TowerLaws.evalFrom, evalFrom_zeros,
    Lean.Grind.Semiring.zero_mul, Lean.Grind.Semiring.add_zero, Lean.Grind.AddCommMonoid.zero_add,
    Lean.Grind.Semiring.one_mul, Lean.Grind.Semiring.pow_succ, Lean.Grind.Semiring.pow_zero]

private theorem exists_generator (t : Tower R) (ht : t.Valid) (index : Fin t.depth) :
    ∃ v : t.Element, ∀ (T : Type u) [Lean.Grind.CommRing T] (f : RingMap R T) (x : Nat → T),
      t.eval f x v.val = x index.val := by
  induction t with
  | base => exact Fin.elim0 index
  | step lower coeffs ih =>
    by_cases smaller : index.val < lower.depth
    · obtain ⟨v, hv⟩ := ih ht.1 ⟨index.val, smaller⟩
      refine ⟨padElement (.step .refl) ht v, ?_⟩
      intro T _ f x
      rw [eval_padElement]
      exact hv T f x
    · have outer : index.val = lower.depth := by
        have bound : index.val < lower.depth + 1 := index.isLt
        omega
      rw [outer]
      exact exists_topGenerator lower coeffs ht

/-- Every polynomial expression has a full-width representation in all compatible rings. -/
theorem exists_termElement (t : Tower R) (ht : t.Valid) (term : Term R t.depth) :
    ∃ v : t.Element, ∀ (T : Type u) [Lean.Grind.CommRing T] (f : RingMap R T) (x : Nat → T),
      t.Realizes f x → t.eval f x v.val = term.eval f x := by
  induction term with
  | const c =>
    exact ⟨constElement t ht c, fun _ _ f x _ => eval_constElement t ht c f x⟩
  | gen index =>
    obtain ⟨v, hv⟩ := exists_generator t ht index
    exact ⟨v, fun T _ f x _ => hv T f x⟩
  | add left right ihLeft ihRight =>
    obtain ⟨a, ha⟩ := ihLeft
    obtain ⟨b, hb⟩ := ihRight
    refine ⟨t.addElement a b, ?_⟩
    intro T _ f x model
    rw [Term.eval, eval_addElement, ha T f x model, hb T f x model]
  | mul left right ihLeft ihRight =>
    obtain ⟨a, ha⟩ := ihLeft
    obtain ⟨b, hb⟩ := ihRight
    refine ⟨t.multiply ht a b, ?_⟩
    intro T _ f x model
    rw [Term.eval, eval_multiply t ht a b f x model, ha T f x model, hb T f x model]
  | neg body ih =>
    obtain ⟨a, ha⟩ := ih
    refine ⟨t.multiply ht (constElement t ht (-1)) a, ?_⟩
    intro T _ f x model
    rw [Term.eval, eval_multiply t ht _ _ f x model, eval_constElement, f.map_neg, f.map_one,
      ha T f x model]
    rw [Lean.Grind.Ring.neg_mul, Lean.Grind.Semiring.one_mul]

/-- Every class in a valid tower's quotient has a representative of the tower's width. -/
theorem exists_element (t : Tower R) (ht : t.Valid) (a : t.Algebra) :
    ∃ v : t.Element, t.encode v.val = a := by
  refine Quotient.inductionOn a ?_
  intro term
  obtain ⟨v, hv⟩ := exists_termElement t ht term
  refine ⟨v, Algebra.eq_of_eval_eq ?_⟩
  intro T _ f x model
  rw [eval_encode]
  exact hv T f x model

#print axioms exists_termElement
#print axioms exists_element

end TowerSpec.Tower
