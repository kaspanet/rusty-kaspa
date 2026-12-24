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

theorem operate_eval (t : Tower R) (ht : t.Valid) (op : FieldTower.FieldOp) (x y : t.Element)
    {S : Type w} [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S) (hr : t.Realizes f g) :
    t.eval f g (operate t ht op x y).val = evalOp op (t.eval f g x.val) (t.eval f g y.val) := by
  cases op with
  | Add => exact t.eval_addElement f g x y
  | Sub => exact t.eval_subElement f g x y
  | Mul => exact t.eval_multiply ht x y f g hr

theorem exact_coefficients (t p q : Tower R) (ht : t.Valid) (pr : p.IsPrefix t) (qr : q.IsPrefix t)
    (op : FieldTower.FieldOp) (x y z : List R) (hx : x.length = p.width) (hy : y.length = q.width)
    (hz : z.length = t.width)
    (value : ∀ (S : Type w) [Lean.Grind.CommRing S] (f : RingMap R S) (g : Nat → S),
      t.Realizes f g → t.eval f g z = evalOp op (p.eval f g x) (q.eval f g y)) :
    ExactCoefficients t op x y z := by
  have left := hx.trans_le (pr.width_le ht)
  have right := hy.trans_le (qr.width_le ht)
  refine ⟨ht, left, right, ?_⟩
  apply t.eq_of_eval_eq ht hz (operate t ht op (promoteElement t x left) (promoteElement t y right)).property
  intro S _ f g model
  rw [value S f g model, operate_eval t ht op _ _ f g model]
  simp only [promoteElement, promoteCoefficients, hx, hy, pr.eval_pad ht f g hx, qr.eval_pad ht f g hy]

end FieldTowerVerification
