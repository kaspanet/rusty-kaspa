import CodecResidue

namespace FieldTowerVerification

open Aeneas Aeneas.Std

/-- The residue API requires a nonempty, minimally encoded
modulus greater than one and no wider than the supported byte limit. -/
def ModulusAccepted (bytes : List U8) (limit : Nat) : Prop :=
  bytes ≠ [] ∧ bytes.getLast? ≠ some (0#u8) ∧ bytes ≠ [1#u8] ∧ bytes.length ≤ limit

end FieldTowerVerification
