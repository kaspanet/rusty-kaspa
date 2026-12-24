import PublicSpec
import TowerLevels
import TowerUnique
import TowerSubtraction
import CodecProofs

namespace FieldTowerVerification

open Aeneas.Std TowerSpec

universe w
variable {R : Type w}

theorem valid_prefix {p t : Tower R} (h : p.IsPrefix t) (ht : t.Valid) : p.Valid := by
  induction h with
  | refl => exact ht
  | step _ ih => exact ih ht.1

theorem common_target {p q t : Tower R} (ht : t.Valid) (hp : p.IsPrefix t) (hq : q.IsPrefix t) :
    ∃ target, p.IsPrefix target ∧ q.IsPrefix target ∧ target.IsPrefix t ∧
      target.depth = max p.depth q.depth ∧ target.width = max p.width q.width := by
  rcases Nat.le_total p.depth q.depth with h | h
  · have le := hp.of_depth_le hq h
    exact ⟨q, le, .refl, hq, (Nat.max_eq_right h).symm,
      (Nat.max_eq_right (le.width_le (valid_prefix hq ht))).symm⟩
  · have le := hq.of_depth_le hp h
    exact ⟨p, .refl, le, hp, (Nat.max_eq_left h).symm,
      (Nat.max_eq_left (le.width_le (valid_prefix hp ht))).symm⟩

theorem checked_inputs {codec : CoefficientCodec R} {degrees : List Nat} {a b : List U8}
    {i : DecodedOperands R} (ok : checkOperands codec degrees a b = .ok i) :
    findLevel codec.width a.length degrees = some (i.leftLevel, i.leftDegree) ∧
    findLevel codec.width b.length degrees = some (i.rightLevel, i.rightDegree) ∧
    codec.decodeBytes a = some i.left ∧ codec.decodeBytes b = some i.right := by
  unfold checkOperands at ok
  split at ok <;> try contradiction
  split at ok <;> try contradiction
  split at ok <;> try contradiction
  split at ok <;> try contradiction
  cases ok
  exact ⟨by assumption, by assumption, by assumption, by assumption⟩

theorem operand_error_of_check [Zero R] [DecidableEq R] (codec : CoefficientCodec R)
    (t : Tower R) (ht : t.Valid) (fits : t.width * codec.width ≤ Usize.max)
    (a b : List U8) (e : FieldTower.TowerError)
    (error : checkOperands codec ((levelsOf t).map Prod.fst) a b = .error e) :
    OperandError codec t a b e := by
  have missing (bytes : List U8)
      (noneFound : findLevel codec.width bytes.length ((levelsOf t).map Prod.fst) = none) :
      ¬ hasWidth codec t bytes := by
    rintro ⟨p, hp, hw⟩
    exact (findLevel_eq_none_iff t ht _ _ codec.width_pos fits).mp noneFound p hp hw
  have found (bytes : List U8) (level degree : Nat)
      (someFound : findLevel codec.width bytes.length ((levelsOf t).map Prod.fst) = some (level, degree)) :
      hasWidth codec t bytes := by
    obtain ⟨p, hp, _, _, hw⟩ :=
      (findLevel_eq_some_iff t ht _ _ _ _ codec.width_pos fits).mp someFound
    exact ⟨p, hp, hw⟩
  unfold checkOperands at error
  split at error
  · cases error
    exact .inl ⟨rfl, .inl (missing a (by assumption))⟩
  · rename_i ta da la
    split at error
    · cases error
      exact .inl ⟨rfl, .inr (missing b (by assumption))⟩
    · rename_i tb db lb
      split at error
      · cases error
        exact .inr ⟨rfl, found a _ _ la, found b _ _ lb, .inl (by assumption)⟩
      · split at error
        · cases error
          exact .inr ⟨rfl, found a _ _ la, found b _ _ lb, .inr (by assumption)⟩
        · contradiction

variable [Lean.Grind.CommRing R]

def promoteElement (t : Tower R) (xs : List R) (h : xs.length ≤ t.width) : t.Element :=
  ⟨promoteCoefficients t.width xs, by simp [promoteCoefficients]; omega⟩

def operate (t : Tower R) (ht : t.Valid) (op : FieldTower.FieldOp) (x y : t.Element) : t.Element :=
  match op with
  | .Add => t.addElement x y
  | .Sub => t.subElement x y
  | .Mul => t.multiply ht x y

theorem operate_eval (t : Tower R) (ht : t.Valid) (op : FieldTower.FieldOp) (x y : t.Element)
    {S : Type w} [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S) (hr : t.Realizes f g) :
    t.eval f g (operate t ht op x y).val = evalOp op (t.eval f g x.val) (t.eval f g y.val) := by
  cases op with
  | Add => exact t.eval_addElement f g x y
  | Sub => exact t.eval_subElement f g x y
  | Mul => exact t.eval_multiply ht x y f g hr

end FieldTowerVerification
