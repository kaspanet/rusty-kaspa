import CodecRefinement
import CodecWitness

/-!
# What the Rust byte codec guarantees

Read `CodecSpec.lean` for the coefficient codec and backend contract.
`FieldTower.Tower.decode` and `.encode` below are generated from Rust.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : (coeff : E) → Prop}
  (base : FieldTower.Base B E) (b : B)
  (repr : (coeff : E) → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)

-- Given complete chunks and a matching buffer, decoding checks canonicality.
example (width : Usize) (input : Slice U8) (out : Slice E) (hw : width.val = codec.width)
    (shape : input.val.length = out.val.length * codec.width) :
    FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst b width input out ⦃ result =>
      result.2.val.length = out.val.length ∧
      match result.1 with
      | .Ok _ => AllCoeffs P result.2.val ∧ input.val = codec.encodeBytes (result.2.val.map repr) ∧
          input.val.length = result.2.val.length * codec.width
      | .Err err => err = .NonCanonicalElement ∧ ∀ cs, input.val ≠ codec.encodeBytes cs ⦄ :=
  decode_full_chunks base b repr codec laws width input out hw shape

-- Encode every coefficient in its input position, using exactly `width` bytes each.
example (values : Slice E) (capacity : Usize) (fits : values.val.length * codec.width ≤ Usize.max)
    (valid : AllCoeffs P values.val) :
    FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst b values capacity ⦃ result =>
      result.val = codec.encodeBytes (values.val.map repr) ∧
        result.val.length = values.val.length * codec.width ⦄ :=
  encode_full_chunks base b repr codec laws values capacity fits valid

-- Compose the generated methods. The recovered coefficients represent the originals.
example (width capacity : Usize) (values : Slice E) (hw : width.val = codec.width)
    (fits : values.val.length * codec.width ≤ Usize.max)
    (valid : AllCoeffs P values.val) :
    (do
      let bytes ← FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst b values capacity
      FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst b width
        (Slice.from bytes.val bytes.property) values) ⦃ result =>
      result.1 = .Ok () ∧ result.2.val.map repr = values.val.map repr ⦄ :=
  decode_after_encode base b repr codec laws width capacity values hw fits valid

-- Every accepted full-width byte string survives decoding and re-encoding.
example (width : Usize) (input : Slice U8) (out : Slice E) (hw : width.val = codec.width)
    (shape : input.val.length = out.val.length * codec.width) :
    (do
      let (status, decoded) ← FieldTower.Tower.decode base base.corecloneCloneInst base.corecmpPartialEqInst
        b width input out
      match status with
      | .Ok _ =>
        let encoded ← FieldTower.Tower.encode base base.corecloneCloneInst base.corecmpPartialEqInst
          b decoded input.len
        Result.ok (core.result.Result.Ok encoded)
      | .Err err => Result.ok (core.result.Result.Err err)) ⦃ result =>
      match result with
      | .Ok encoded => encoded.val = input.val
      | .Err err => err = .NonCanonicalElement ∧ ∀ cs, input.val ≠ codec.encodeBytes cs ⦄ :=
  encode_after_decode base b repr codec laws width input out hw shape

-- Pure little-endian residue decoding rejects values outside the canonical range.
example (p : Nat) (input : List U8) :
    decodeResidue p input = none ↔ p ≤ littleEndianValue input :=
  decodeResidue_eq_none_iff p input

-- At the integer-model boundary, zero-padding to a limb buffer preserves decoding.
example (p capacity : Nat) (input : List U8) :
    decodeResidue p (input ++ List.replicate (capacity - input.length) (0#u8)) = decodeResidue p input :=
  decodeResidue_padded p capacity input

-- The low prefix of a limb encoding is the canonical coefficient encoding.
example (p width capacity : Nat) (hw : 0 < width) (hfit : p ≤ 256 ^ width)
    (hcapacity : width ≤ capacity) (c : Fin p) :
    (littleEndianBytes capacity c.val).take width = (residueCodec p width hw hfit).encodeCoeff c :=
  residueCodec_encode_limb_prefix p width capacity hw hfit hcapacity c

-- The Lean Mod17 backend discharges the generic codec contract.
example : CodecLaws mod17 () id mod17Codec := mod17_codec_laws

end FieldTowerVerification
