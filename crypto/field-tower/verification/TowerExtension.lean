import TowerExtensionSpec
import TowerOperators
import TowerRecurrence

namespace TowerSpec

universe u
variable {S : Type u} [Lean.Grind.CommRing S]

private theorem shift_act_zero (r : List S) (u : Nat → S) (hu : Follows r u) (n : Nat) :
    ShiftRing.act (0 : ShiftRing (Follows r)) u hu n = 0 := by
  calc
    ShiftRing.act (0 : ShiftRing (Follows r)) u hu n =
        ShiftRing.act ((ShiftRing.embed (Follows r)).toFun 0 * 1) u hu n := by
      rw [(ShiftRing.embed (Follows r)).map_zero, Lean.Grind.Semiring.zero_mul]
    _ = 0 := by rw [ShiftRing.act_scalar_mul, Lean.Grind.Semiring.zero_mul]

private theorem shift_act_pow_mul (r : List S) (i : Nat) (a : ShiftRing (Follows r))
    (u : Nat → S) (hu : Follows r u) (n : Nat) :
    ShiftRing.act (ShiftRing.shift (Follows r) ^ i * a) u hu n =
      ShiftRing.act a u hu (n + i) := by
  induction i generalizing n with
  | zero => rw [Lean.Grind.Semiring.pow_zero, Lean.Grind.Semiring.one_mul, Nat.add_zero]
  | succ i ih =>
    have mulShift :
        ShiftRing.shift (Follows r) ^ (i + 1) * a =
          ShiftRing.shift (Follows r) * (ShiftRing.shift (Follows r) ^ i * a) := by
      rw [Lean.Grind.Semiring.pow_succ]
      grind
    rw [mulShift, ShiftRing.act_shift_mul, ih]
    rw [show n + 1 + i = n + (i + 1) by omega]

private theorem shift_act_pow (r : List S) (i : Nat)
    (u : Nat → S) (hu : Follows r u) (n : Nat) :
    ShiftRing.act (ShiftRing.shift (Follows r) ^ i) u hu n = u (n + i) := by
  rw [← Lean.Grind.Semiring.mul_one (ShiftRing.shift (Follows r) ^ i),
    shift_act_pow_mul, ShiftRing.act_one]

private theorem shift_act_eval (r a : List S) (i : Nat)
    (u : Nat → S) (hu : Follows r u) (n : Nat) :
    ShiftRing.act (TowerLaws.evalFrom (ShiftRing.shift (Follows r)) i
      (a.map (ShiftRing.embed (Follows r)).toFun)) u hu n = weight a u (n + i) := by
  induction a generalizing i with
  | nil => exact shift_act_zero r u hu n
  | cons c a ih =>
    simp only [List.map_cons, TowerLaws.evalFrom, ShiftRing.act_add, ShiftRing.act_scalar_mul,
      shift_act_pow, ih, weight]
    rw [show n + (i + 1) = n + i + 1 by omega]

/-- Shift on sequences subject to the recurrence gives a root whose bounded
polynomial evaluations distinguish all coefficient lists. -/
theorem monicExtensions : HasMonicExtensions.{u} := by
  intro S _ r _hk
  refine ⟨ShiftRing (Follows r), inferInstance, ShiftRing.embed (Follows r),
    ShiftRing.shift (Follows r), ?_, ?_⟩
  · apply ShiftRing.ext
    intro u hu n
    rw [shift_act_pow, shift_act_eval, Nat.add_zero]
    exact hu n
  · intro a b ha hb equalEvaluations
    apply weight_separates r a b ha hb
    intro u hu
    have equalActions := congrArg (fun a : ShiftRing (Follows r) => ShiftRing.act a u hu 0)
      equalEvaluations
    simpa only [shift_act_eval, Nat.zero_add] using equalActions

end TowerSpec

#print axioms TowerSpec.monicExtensions
