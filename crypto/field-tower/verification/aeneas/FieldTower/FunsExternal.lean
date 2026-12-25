module
public import FieldTower.Types

@[expose] public section

open Aeneas Aeneas.Std FieldTower

/-!
# Models of external primitives

These executable definitions give the numerical operations used in the
extracted adapter. Connecting the external Rust implementations to these
definitions requires a separate library refinement.
-/

namespace RuintModel

def radix (bits : Usize) : Nat := 2 ^ bits.val

def byteWidth (bits : Usize) : Nat := (bits.val + 7) / 8

def wrap (bits limbs : Usize) (value : Nat) : ruint.Uint bits limbs :=
  ⟨value % radix bits, Nat.mod_lt _ (Nat.two_pow_pos _)⟩

def readBytes (bytes : List U8) : Nat :=
  match bytes with
  | [] => 0
  | b :: rest => b.val + 256 * readBytes rest

def writeBytes (width value : Nat) : List U8 :=
  match width with
  | 0 => []
  | remaining + 1 =>
    U8.ofNat (value % 256) (by have := Nat.mod_lt value (by decide : 0 < 256); scalar_tac) ::
      writeBytes remaining (value / 256)

theorem writeBytes_length (width value : Nat) : (writeBytes width value).length = width := by
  induction width generalizing value with
  | zero => rfl
  | succ width ih => simp [writeBytes, ih]

end RuintModel

def alloc.borrow.Cow.Insts.CoreOpsDerefDeref.deref
    {B O : Type _} (owned : alloc.borrow.ToOwned B O) (cow : alloc.borrow.Cow B O) : Result B :=
  match cow with
  | .Borrowed view => .ok view
  | .Owned value => owned.coreborrowBorrowInst.borrow value

def alloc.vec.Vec.Insts.CoreBorrowBorrowSlice.borrow {T : Type _} (_allocator : Type _) (v : alloc.vec.Vec T) :
    Result (Slice T) := .ok v.deref

def Slice.Insts.AllocBorrowToOwnedVec.to_owned {T : Type _} (clone : core.clone.Clone T) (s : Slice T) :
    Result (alloc.vec.Vec T) := alloc.slice.Slice.to_vec clone s

def ruint.add.Uint.overflowing_add {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result (ruint.Uint BITS LIMBS × Bool) :=
  .ok (RuintModel.wrap BITS LIMBS (a.val + b.val), decide (RuintModel.radix BITS ≤ a.val + b.val))

def ruint.add.Uint.overflowing_sub {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result (ruint.Uint BITS LIMBS × Bool) :=
  .ok (RuintModel.wrap BITS LIMBS (a.val + RuintModel.radix BITS - b.val), decide (a.val < b.val))

def ruint.add.Uint.wrapping_add {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result (ruint.Uint BITS LIMBS) :=
  .ok (RuintModel.wrap BITS LIMBS (a.val + b.val))

def ruint.add.Uint.wrapping_sub {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result (ruint.Uint BITS LIMBS) :=
  .ok (RuintModel.wrap BITS LIMBS (a.val + RuintModel.radix BITS - b.val))

def ruint.bytes.Uint.as_le_bytes {BITS LIMBS : Usize} (x : ruint.Uint BITS LIMBS) :
    Result (alloc.borrow.Cow (Slice U8) (alloc.vec.Vec U8)) :=
  .ok (.Borrowed (Slice.from (RuintModel.writeBytes (RuintModel.byteWidth BITS) x.val) (by
    rw [RuintModel.writeBytes_length]
    have h : BITS.val ≤ Usize.max := by scalar_tac
    unfold RuintModel.byteWidth
    omega)))

def ruint.bytes.Uint.from_le_slice (BITS LIMBS : Usize) (bytes : Slice U8) : Result (ruint.Uint BITS LIMBS) :=
  let n := RuintModel.readBytes bytes.val
  if h : bytes.val.length ≤ RuintModel.byteWidth BITS ∧ n < RuintModel.radix BITS then
    .ok ⟨n, h.2⟩
  else .fail .panic

def ruint.Uint.Insts.CoreCmpPartialOrdUint.ge {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result Bool := .ok (decide (b.val ≤ a.val))

def ruint.Uint.Insts.CoreCmpPartialOrdUint.lt {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result Bool := .ok (decide (a.val < b.val))

def ruint.Uint.Insts.CoreCloneClone.clone {BITS LIMBS : Usize} (x : ruint.Uint BITS LIMBS) :
    Result (ruint.Uint BITS LIMBS) := .ok x

def ruint.Uint.Insts.CoreCmpPartialEqUint.eq {BITS LIMBS : Usize} (a b : ruint.Uint BITS LIMBS) :
    Result Bool := .ok (decide (a.val = b.val))

def ruint.Uint.ZERO (BITS LIMBS : Usize) : Result (ruint.Uint BITS LIMBS) :=
  .ok (RuintModel.wrap BITS LIMBS 0)

def ruint.modular.Uint.mul_mod {BITS LIMBS : Usize} (a b modulus : ruint.Uint BITS LIMBS) :
    Result (ruint.Uint BITS LIMBS) :=
  .ok (RuintModel.wrap BITS LIMBS (if modulus.val = 0 then 0 else a.val * b.val % modulus.val))

/-- The bit capacity exposed by the library's Uint::BITS constant. -/
def ruint.Uint.BITS_1 (BITS : Usize) (_LIMBS : Usize) : Result Usize := .ok BITS
