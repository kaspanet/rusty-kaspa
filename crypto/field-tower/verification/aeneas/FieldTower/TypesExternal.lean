module
public import Aeneas

@[expose] public section

open Aeneas.Std

/-!
# Integer model for the external `ruint` type

The Rust type stores `LIMBS` 64-bit words, with `LIMBS` equal to
`ceil(BITS / 64)` for the supported types. The model keeps the exact
`BITS`-bit numerical range and the Rust type's two parameters.
-/

abbrev ruint.Uint (BITS : Usize) (_LIMBS : Usize) := Fin (2 ^ BITS.val)
