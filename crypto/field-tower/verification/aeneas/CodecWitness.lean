import CodecResidue
import Mod17

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP

def mod17Codec : CoefficientCodec (Fin 17) := residueCodec 17 1 (by decide) (by decide)

/-- The Lean Mod17 backend implements the same little-endian codec as the
generic residue model, with one byte per coefficient. -/
theorem mod17_codec_laws : CodecLaws mod17 () id mod17Codec := by
  constructor
  · exact (spec_ok _).mpr (by simp [mod17Codec, residueCodec])
  · intro bytes hshape
    have hlen : bytes.val.length = 1 := by
      exact hshape
    obtain ⟨byte, hbyte⟩ := List.length_eq_one_iff.mp hlen
    unfold mod17
    apply (spec_ok _).mpr
    simp [hbyte, mod17Codec, residueCodec, decodeResidue, littleEndianValue]
  · intro c bytes hlen
    have hlen' : bytes.val.length < Usize.max := by
      change bytes.val.length + 1 ≤ Usize.max at hlen
      omega
    unfold mod17
    apply spec_mono (alloc.vec.Vec.push_spec _ _ hlen')
    intro output ho
    have hc : c.val < 256 := by have := c.isLt; omega
    simpa [mod17Codec, residueCodec, littleEndianBytes, Nat.mod_eq_of_lt hc] using ho

end FieldTowerVerification
