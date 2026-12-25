import BaseSpec
import Mod17

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

theorem mod17_arithmetic_laws : ArithmeticLaws mod17 () (id : Fin 17 → Fin 17) := by
  constructor
  · simp [mod17]
  · intro x y
    simp [mod17]
  · intro x y
    simp [mod17]
  · intro x y
    simp [mod17]
  · intro sum x y
    simp [mod17]
  · intro x
    simp [mod17, BuiltinClone]
  · intro x y
    by_cases same : x = y <;> simp [mod17, same]

end FieldTowerVerification
