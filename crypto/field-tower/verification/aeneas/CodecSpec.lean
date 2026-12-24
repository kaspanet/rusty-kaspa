import FieldTower

/-!
# Byte representation of coefficients and elements

Chunks occur in increasing order of powers, as in `TowerSpec.blocks`.
The Rust callers supply a full-width chunk for each slot in the output
buffer. The refinement uses the mathematical decoder on precisely those
inputs.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w

/-- The canonical byte string is unique for each mathematical coefficient.
The short-chunk behavior of this pure function is unconstrained. -/
structure CoefficientCodec (R : Type w) where
  width : Nat
  width_pos : 0 < width
  decodeCoeff : List U8 → Option R
  encodeCoeff : R → List U8
  encode_length : ∀ c, (encodeCoeff c).length = width
  canonical : ∀ bytes c, bytes.length = width →
    (decodeCoeff bytes = some c ↔ bytes = encodeCoeff c)

variable {R : Type w}

/-- Decode consecutive chunks, retaining their original order. -/
def CoefficientCodec.decodeBytes (codec : CoefficientCodec R) : List U8 → Option (List R)
  | [] => some []
  | b :: bytes => do
    let input := b :: bytes
    let head ← codec.decodeCoeff (input.take codec.width)
    let tail ← codec.decodeBytes (input.drop codec.width)
    some (head :: tail)
termination_by bytes => bytes.length
decreasing_by
  have := codec.width_pos
  simp only [List.length_cons, List.length_drop]
  omega

/-- Concatenate one canonical chunk per coefficient in the input order. -/
def CoefficientCodec.encodeBytes (codec : CoefficientCodec R) (cs : List R) : List U8 :=
  cs.flatMap codec.encodeCoeff

/-- The only backend operations used by the byte codec. Decode receives a
complete chunk. Encode's resulting vector length must fit in `usize`. -/
structure CodecLaws {B : Type u} {E : Type v} (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) : Prop where
  width : base.width b ⦃ size => size.val = codec.width ⦄
  decode : ∀ (bytes : Slice U8), bytes.val.length = codec.width →
    base.decode b bytes ⦃ value => value.map repr = codec.decodeCoeff bytes.val ⦄
  encode : ∀ (e : E) (out : alloc.vec.Vec U8), out.val.length + codec.width ≤ Usize.max →
    base.encode b e out ⦃ result => result.val = out.val ++ codec.encodeCoeff (repr e) ⦄

/-- Interpret a low-byte-first integer. Missing high bytes are zero. -/
def littleEndianValue : List U8 → Nat
  | [] => 0
  | b :: bytes => b.val + 256 * littleEndianValue bytes

/-- Interpret the x86-64 limbs of a `Uint` in increasing order of significance. -/
def littleEndianLimbs : List U64 → Nat
  | [] => 0
  | word :: words => word.val + 2 ^ 64 * littleEndianLimbs words

/-- The low `width` bytes of an integer, in least to most significant order. -/
def littleEndianBytes : Nat → Nat → List U8
  | 0, _ => []
  | width + 1, value =>
    U8.ofNat (value % 256) (by have := Nat.mod_lt value (by decide : 0 < 256); scalar_tac) ::
      littleEndianBytes width (value / 256)

/-- The byte decoder intended by `Mont::decode`, including short chunks. -/
def decodeResidue (p : Nat) (bytes : List U8) : Option (Fin p) :=
  if h : littleEndianValue bytes < p then some ⟨littleEndianValue bytes, h⟩ else none

end FieldTowerVerification
