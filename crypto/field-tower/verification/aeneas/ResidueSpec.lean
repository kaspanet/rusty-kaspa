import PublicSpec
import ModulusProof

/-!
# Byte-level specification of the production residue tower

The modulus, descriptor and both operands are byte slices. The first result
distinguishes modulus rejection from descriptor and operand errors. A valid
modulus selects the ordinary residue ring, including for composite moduli.
-/

namespace FieldTowerVerification

open Aeneas Aeneas.Std TowerSpec
open FieldTower.residues (ResidueTower DefineError)
open FieldTower.coefficients.ResiduesU64.Insts (Field_towerBaseU64)
open FieldTower.coefficients.ResiduesUint.Insts (Field_towerBaseUint)

/-- Compose the two extracted public methods. Only a rejected modulus yields
`none`. Every tower error is returned unchanged. -/
def runResidues (modulus desc : Slice U8) (op : FieldTower.FieldOp) (a b : Slice U8) :
    Result (Option (core.result.Result (alloc.vec.Vec U8) FieldTower.TowerError)) := do
  let tower ← ResidueTower.define modulus desc
  match tower with
  | .Err .InvalidModulus => .ok none
  | .Err (.Tower e) => .ok (some (.Err e))
  | .Ok tower =>
    let (status, _) ← ResidueTower.apply tower op a b
    .ok (some status)

def modulusCodec (m : List U8) (h : ModulusAccepted m 512) : CoefficientCodec (Fin (littleEndianValue m)) :=
  residueCodec _ m.length (List.length_pos_iff.mpr h.1) (littleEndianValue_lt m).le

open Classical in
def ResidueResult (m desc : List U8) (op : FieldTower.FieldOp) (a b : List U8)
    (result : Option (core.result.Result (alloc.vec.Vec U8) FieldTower.TowerError)) : Prop :=
  if h : ModulusAccepted m 512 then
    letI : Fact (ModulusAccepted m 512) := ⟨h⟩
    ∃ status, result = some status ∧ PublicResult (modulusCodec m h) desc op a b status
  else result = none

variable {R : Type} [Lean.Grind.CommRing R] [DecidableEq R]

/-- Only the stored reduction terms must be canonical between operations.
All working buffers may hold arbitrary data. -/
def Prepared {B E : Type} (ops : FieldTower.Base B E) (self : FieldTower.Tower B E)
    (codec : CoefficientCodec R) (t : Tower R) : Prop :=
  ∃ (repr : (coeff : E) → R) (P : (coeff : E) → Prop), CanonicalCodec ops self.base repr codec P ∧
    CanonicalArithmetic ops self.base repr P ∧ t.Valid ∧ self.width.val = codec.width ∧
    representedLevels repr self = levelsOf t ∧ representedIndex self.index = indicesOf codec.width t ∧
    t.width ≤ 256 ∧ t.width * codec.width ≤ Usize.max ∧ BufferShape self t.width ∧
    ValidLevels P self.levels.val

def Ready (self : ResidueTower) (codec : CoefficientCodec R) (t : Tower R) : Prop :=
  match self with
  | .B64 x => Prepared Field_towerBaseU64 x codec t
  | .B128 x => Prepared (Field_towerBaseUint 128#usize 2#usize) x codec t
  | .B256 x => Prepared (Field_towerBaseUint 256#usize 4#usize) x codec t
  | .B512 x => Prepared (Field_towerBaseUint 512#usize 8#usize) x codec t
  | .B1024 x => Prepared (Field_towerBaseUint 1024#usize 16#usize) x codec t
  | .B2048 x => Prepared (Field_towerBaseUint 2048#usize 32#usize) x codec t
  | .B4096 x => Prepared (Field_towerBaseUint 4096#usize 64#usize) x codec t

/-- The constructor selects the smallest supported integer capacity that
holds a minimally encoded modulus of this many bytes. -/
def UsesBackend (width : Nat) (self : ResidueTower) : Prop :=
  match self with
  | .B64 _ => 1 ≤ width ∧ width ≤ 8
  | .B128 _ => 8 < width ∧ width ≤ 16
  | .B256 _ => 16 < width ∧ width ≤ 32
  | .B512 _ => 32 < width ∧ width ≤ 64
  | .B1024 _ => 64 < width ∧ width ≤ 128
  | .B2048 _ => 128 < width ∧ width ≤ 256
  | .B4096 _ => 256 < width ∧ width ≤ 512

def Parsed (codec : CoefficientCodec R) (desc : List U8)
    (result : core.result.Result ResidueTower DefineError) : Prop :=
  match parseDescriptor codec desc with
  | .error e => result = .Err (.Tower e)
  | .ok t => ∃ self, result = .Ok self ∧ UsesBackend codec.width self ∧ Ready self codec t

open Classical in
def DefinitionResult (m desc : List U8) (result : core.result.Result ResidueTower DefineError) : Prop :=
  if h : ModulusAccepted m 512 then
    letI : Fact (ModulusAccepted m 512) := ⟨h⟩
    Parsed (modulusCodec m h) desc result
  else result = .Err .InvalidModulus

end FieldTowerVerification
