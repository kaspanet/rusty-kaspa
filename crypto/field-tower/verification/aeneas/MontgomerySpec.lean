import Mathlib.Data.Nat.ModEq

namespace FieldTowerVerification.Montgomery

/-- The radix is the size of one limb. The low-limb parameter cancels the
least significant limb before the division by radix. -/
def reductionDigit (radix modulus negInv value : Nat) : Nat :=
  let digit := (value % radix * negInv) % radix
  (value + digit * modulus) / radix

def reductionRounds (radix modulus negInv : Nat) : Nat → Nat → Nat
  | 0, value => value
  | limbs + 1, value =>
    reductionRounds radix modulus negInv limbs (reductionDigit radix modulus negInv value)

/-- Integer model of Montgomery reduction, followed by one subtraction.
The limb implementation must compute this model on its bounded input. -/
def reduce (radix modulus negInv limbs value : Nat) : Nat :=
  let candidate := reductionRounds radix modulus negInv limbs value
  if modulus ≤ candidate then candidate - modulus else candidate

/-- The same modulus and radix are used for all operands in an operation. -/
structure Parameters where
  radix : Nat
  modulus : Nat
  negInv : Nat
  limbs : Nat
  radix_pos : 0 < radix
  modulus_pos : 0 < modulus
  modulus_fits : modulus ≤ radix ^ limbs
  coprime : modulus.Coprime radix
  inverse : (radix ∣ 1 + negInv * modulus)

def Parameters.scale (params : Parameters) : Nat := params.radix ^ params.limbs

def Parameters.store (params : Parameters) (coefficient : Nat) : Nat :=
  coefficient * params.scale % params.modulus

def Parameters.reduce (params : Parameters) (value : Nat) : Nat :=
  Montgomery.reduce params.radix params.modulus params.negInv params.limbs value

def subtractMod (modulus left right : Nat) : Nat :=
  (left + modulus - right) % modulus

end FieldTowerVerification.Montgomery
