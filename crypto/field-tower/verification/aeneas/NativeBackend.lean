import BaseSpec
import NativeArithmetic
import NativeCodec

namespace FieldTowerVerification.Native

open Aeneas Aeneas.Std Aeneas.Std.WP
open FieldTower.coefficients (Residues)

/-- The actual Aeneas translation of the Rust `Base` implementation for `u64`. -/
abbrev nativeOps := FieldTower.coefficients.ResiduesU64.Insts.Field_towerBaseU64

/-- Every live coefficient is an ordinary reduced integer at this modulus. -/
def canonical (base : Residues U64) (x : U64) : Prop := x.val < base.modulus.val

theorem arithmetic_laws (base : Residues U64) [NeZero base.modulus.val] :
    CanonicalArithmetic nativeOps base (repr base.modulus.val) (canonical base) := by
  constructor
  · exact zero_spec base
  · exact add_spec base
  · exact sub_spec base
  · exact mul_spec base
  · exact add_mul_spec base
  · intro x hx
    exact (spec_ok _).mpr ⟨hx, rfl⟩
  · intro x y hx hy
    apply (spec_ok _).mpr
    have values : repr base.modulus.val x = repr base.modulus.val y ↔ x = y := by
      constructor
      · intro h
        apply UScalar.eq_of_val_eq
        exact (repr_val hx).symm.trans ((congrArg Fin.val h).trans (repr_val hy))
      · exact congrArg (repr base.modulus.val)
    change decide (x ≠ y) = decide (repr base.modulus.val x ≠ repr base.modulus.val y)
    by_cases same : x = y
    · simp [same]
    · simp [same, mt values.mp same]

theorem codec_laws (base : Residues U64) [NeZero base.modulus.val] (hw : 0 < base.width.val)
    (hle : base.width.val ≤ 8) (fits : base.modulus.val ≤ 256 ^ base.width.val) :
    CanonicalCodec nativeOps base (repr base.modulus.val)
      (residueCodec base.modulus.val base.width.val hw fits) (canonical base) := by
  constructor
  · exact width_spec base
  · intro bytes hshape
    change bytes.val.length = base.width.val at hshape
    apply spec_mono (decode_spec base bytes (hshape.trans_le hle))
    intro decoded ⟨values, valid⟩
    refine ⟨valid, ?_⟩
    change decoded.map (repr base.modulus.val) = decodeResidue base.modulus.val bytes.val
    apply Option.map_injective (f := Fin.val) (fun _ _ h => Fin.ext h)
    rw [Option.map_map]
    cases decoded with
    | none => exact values
    | some x =>
      have hx := valid x rfl
      simpa only [Option.map_some, Function.comp_def, repr_val hx] using values
  · intro value bytes valid capacity
    apply spec_mono (encode_spec base value bytes hle capacity)
    intro encoded hencoded
    change encoded.val = bytes.val ++ littleEndianBytes base.width.val (repr base.modulus.val value).val
    rw [repr_val valid]
    exact hencoded

end FieldTowerVerification.Native
