import MontgomeryBackend

/-!
# Montgomery arithmetic model

These statements concern the historical Montgomery integer model in
MontgomerySpec.lean. They cover model operations and a composition with
the extracted crypto-bigint byte reader.
-/

namespace FieldTowerVerification.Montgomery

open Aeneas Aeneas.Std Aeneas.Std.WP

-- Every odd modulus has a suitable low-limb parameter for a power-of-two radix.
example (modulus wordBits : Nat) (oddModulus : Odd modulus) :
    ∃ negInv < 2 ^ wordBits, 2 ^ wordBits ∣ 1 + negInv * modulus :=
  exists_negative_inverse (Nat.pow_pos (by decide)) (coprime_of_odd wordBits oddModulus)

-- The result is the reduced representative of the input divided by the scale.
example (params : Parameters) (value : Nat) (hvalue : value < params.modulus * params.scale) :
    params.reduce value < params.modulus ∧
      params.reduce value * params.scale ≡ value [MOD params.modulus] :=
  reduce_spec params value hvalue

-- Encoding via the squared scale, retrieval, and multiplication at one modulus.
example (params : Parameters) (a : Nat) (ha : a < params.modulus) :
    params.reduce (a * (params.scale ^ 2 % params.modulus)) = params.store a :=
  new_correct params a ha

example (params : Parameters) (a : Nat) (ha : a < params.modulus) :
    params.reduce (params.store a) = a :=
  retrieve_correct params a ha

example (params : Parameters) (a b : Nat) :
    params.reduce (params.store a * params.store b) = params.store (a * b) :=
  mul_correct params a b

example (params : Parameters) (a b : Nat) :
    (params.store a + params.store b) % params.modulus = params.store (a + b) :=
  add_correct params a b

example (params : Parameters) (a b : Nat) (hb : b < params.modulus) :
    subtractMod params.modulus (params.store a) (params.store b) =
      params.store (subtractMod params.modulus a b) :=
  sub_correct params a b hb

-- The integer decoder rejects exactly the values outside the canonical range.
example (params : Parameters) (bytes : List U8) :
    (decodeResidue params.modulus bytes).map
      (fun a => params.reduce (a.val * (params.scale ^ 2 % params.modulus))) =
      if littleEndianValue bytes < params.modulus then some (params.store (littleEndianValue bytes)) else none :=
  decode_correct params bytes

example (params : Parameters) (width : Nat) (bytes : List U8)
    (hwidth : bytes.length = width) (hcanonical : littleEndianValue bytes < params.modulus) :
    littleEndianBytes width (params.reduce (params.store (littleEndianValue bytes))) = bytes :=
  canonical_bytes_roundtrip params width bytes hwidth hcanonical

-- The exact padded buffer passed to the extracted reader has the same value
-- as the coefficient bytes. Range checking and conversion here use the model.
example (params : Parameters) (n : Usize)
    (bytes : List U8) (buffer : Slice U8) (fits : bytes.length ≤ 8 * n.val)
    (padded : buffer.val = bytes ++ List.replicate (8 * n.val - bytes.length) (0#u8)) :
    Reduction.uint.encoding.Uint.from_le_slice n buffer ⦃ result =>
      let value := littleEndianLimbs result.limbs.val
      value = littleEndianValue bytes ∧
        (if value < params.modulus then
          some (params.reduce (value * (params.scale ^ 2 % params.modulus))) else none) =
          (decodeResidue params.modulus bytes).map (fun a => params.store a.val) ⦄ :=
  read_padded_montgomery params n bytes buffer fits padded

-- The Lean Montgomery backend satisfies the contracts used by the generated tower.
example (params : Parameters) (width : Usize) [NeZero params.modulus] :
    ArithmeticLaws (modelBase params width) () (repr params) :=
  model_arithmetic_laws params width

example (params : Parameters) (width : Usize)
    (hwidth : 0 < width.val) (hfit : params.modulus ≤ 256 ^ width.val) :
    CodecLaws (modelBase params width) () (repr params)
      (residueCodec params.modulus width.val hwidth hfit) :=
  model_codec_laws params width hwidth hfit

end FieldTowerVerification.Montgomery
