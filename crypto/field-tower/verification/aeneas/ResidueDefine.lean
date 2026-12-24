import ResidueSpec
import NativeBackend
import WideCodec
import DescriptorProof

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP TowerSpec
open FieldTower.residues (ResidueTower DefineError Inner)
open FieldTower.coefficients (Residues)

/-- Each dispatch arm builds a generic tower and tags it with the selected
integer type. The constructor proves all invariants needed for later calls. -/
private theorem pack_spec {B E : Type} (ops : FieldTower.Base B E) (backend : B)
    (pack : FieldTower.Tower B E → ResidueTower)
    (inject : ∀ {R : Type} [Lean.Grind.CommRing R] [DecidableEq R]
      (self : FieldTower.Tower B E) (codec : CoefficientCodec R) (t : Tower R),
      Prepared ops self codec t → Ready (pack self) codec t)
    (m : List U8) (valid : ModulusAccepted m 512) (desc : Slice U8)
    (selected : ∀ self, UsesBackend m.length (pack self))
    (p w : Nat) [NeZero p] (pos : 0 < w) (fit : p ≤ 256 ^ w)
    (hp : p = littleEndianValue m) (hw : w = m.length)
    (repr : E → Fin p) (P : E → Prop) (arithmetic : CanonicalArithmetic ops backend repr P)
    (encoding : CanonicalCodec ops backend repr (residueCodec p w pos fit) P)
    {k : core.result.Result (FieldTower.Tower B E) FieldTower.TowerError →
        Result (core.result.Result ResidueTower DefineError)}
    (ok : ∀ t, k (.Ok t) = .ok (.Ok (pack t)))
    (err : ∀ e, k (.Err e) = .ok (.Err (.Tower e))) :
    (do
      let tower ← FieldTower.Tower.new ops ops.corecloneCloneInst ops.corecmpPartialEqInst backend desc
      k tower) ⦃ result =>
        DefinitionResult m desc.val result ⦄ := by
  subst p w
  apply spec_bind (new_matches_spec ops backend repr (modulusCodec m valid) encoding arithmetic desc)
  intro tower h
  simp only [DefinitionResult, dite_eq_left valid]
  cases tower with
  | Err e =>
    change parseDescriptor (modulusCodec m valid) desc.val = .error e at h
    rw [err]
    apply (spec_ok _).mpr
    simp [Parsed, h]
  | Ok self =>
    obtain ⟨t, parsed, same, width, levels, index, ht, cap, fits, sizes, stored⟩ := h
    subst backend
    rw [ok]
    apply (spec_ok _).mpr
    rw [Parsed, parsed]
    exact ⟨_, rfl, selected self, inject self _ _ ⟨repr, P, encoding, arithmetic, ht, width, levels, index, cap, fits, sizes, stored⟩⟩

private theorem native_define (m desc : Slice U8) (valid : ModulusAccepted m.val 512)
    (fits : m.val.length ≤ 8) :
    (do
      let b ← FieldTower.coefficients.ResiduesU64.new m
      let t ← FieldTower.Tower.new Native.nativeOps Native.nativeOps.corecloneCloneInst
        Native.nativeOps.corecmpPartialEqInst b desc
      match t with
      | .Ok self => Result.ok (core.result.Result.Ok (Inner.B64 self))
      | .Err e => Result.ok (core.result.Result.Err (DefineError.Tower e))) ⦃ result =>
        DefinitionResult m.val desc.val result ⦄ := by
  apply spec_bind (Native.new_spec m fits)
  intro b ⟨hw, hp, hf⟩
  have : NeZero b.modulus.val :=
    ⟨by rw [hp]; have := ((modulus_accepted_iff _ _).mp valid).1; omega⟩
  have pos : 0 < b.width.val := hw.symm ▸ List.length_pos_iff.mpr valid.1
  refine pack_spec Native.nativeOps b Inner.B64 (fun _ _ _ h => h) m.val valid desc
    (fun _ => ⟨List.length_pos_iff.mpr valid.1, fits⟩)
    _ _ pos hf.le hp hw _ _ (Native.arithmetic_laws b)
    (Native.codec_laws b pos (hw.trans_le fits) hf.le) (fun _ => rfl) (fun _ => rfl)

private theorem wide_define (bits limbs : Usize)
    (pack : FieldTower.Tower (Residues (ruint.Uint bits limbs)) (ruint.Uint bits limbs) → ResidueTower)
    (inject : ∀ {R : Type} [Lean.Grind.CommRing R] [DecidableEq R]
      (self : FieldTower.Tower (Residues (ruint.Uint bits limbs)) (ruint.Uint bits limbs))
      (codec : CoefficientCodec R) (t : Tower R),
      Prepared (Wide.wideOps bits limbs) self codec t → Ready (pack self) codec t)
    (m desc : Slice U8) (valid : ModulusAccepted m.val 512) (fits : m.val.length * 8 ≤ bits.val)
    (selected : ∀ self, UsesBackend m.val.length (pack self))
    {k : core.result.Result
        (FieldTower.Tower (Residues (ruint.Uint bits limbs)) (ruint.Uint bits limbs)) FieldTower.TowerError →
        Result (core.result.Result ResidueTower DefineError)}
    (ok : ∀ t, k (.Ok t) = .ok (.Ok (pack t)))
    (err : ∀ e, k (.Err e) = .ok (.Err (.Tower e))) :
    (do
      let b ← FieldTower.coefficients.ResiduesUint.new bits limbs m
      let t ← FieldTower.Tower.new (Wide.wideOps bits limbs) (Wide.wideOps bits limbs).corecloneCloneInst
        (Wide.wideOps bits limbs).corecmpPartialEqInst b desc
      k t) ⦃ result =>
        DefinitionResult m.val desc.val result ⦄ := by
  apply spec_bind (Wide.new_spec bits limbs m fits)
  intro b ⟨hw, hp, hf⟩
  have : NeZero b.modulus.val :=
    ⟨by rw [hp]; have := ((modulus_accepted_iff _ _).mp valid).1; omega⟩
  have pos : 0 < b.width.val := hw.symm ▸ List.length_pos_iff.mpr valid.1
  refine pack_spec (Wide.wideOps bits limbs) b pack inject m.val valid desc selected
    _ _ pos hf.le hp hw _ _ (Wide.arithmetic_laws b)
    (Wide.codec_laws b pos (by rwa [hw]) hf.le) ok err

private theorem capacity64 : (UScalar.cast .Usize core.num.U64.BITS).val = 64 := by
  scalar_tac

/-- A dispatch comparison is against the byte capacity, independent of
the host pointer width. -/
private theorem check_capacity (m : Slice U8) (bits : Usize) (n : Nat)
    (size : bits.val = n * 8) :
    (bits / 8#usize : Result Usize) ⦃ width => (m.len ≤ width ↔ m.val.length ≤ n) ⦄ := by
  apply spec_mono (Usize.div_spec bits (y := 8#usize) (by simp))
  intro width hw
  change (m.len.val ≤ width.val ↔ m.val.length ≤ n)
  rw [hw, size, Slice.len_val]
  simp [Slice.length]

set_option maxHeartbeats 2000000 in
theorem residue_define_matches (m desc : Slice U8) :
    ResidueTower.define m desc ⦃ DefinitionResult m.val desc.val ⦄ := by
  unfold ResidueTower.define
  apply spec_bind (valid_modulus_spec m)
  intro yes h
  cases yes with
  | false =>
    have bad : ¬ ModulusAccepted m.val 512 :=
      fun valid => Bool.false_ne_true (h.mpr ⟨valid.1, valid.2.1, valid.2.2.1⟩)
    simp [spec_ok, DefinitionResult, bad]
  | true =>
    obtain ⟨first, last, one⟩ := h.mp rfl
    simp only [ite_true, lift, Aeneas.Std.bind_ok, ruint.Uint.BITS_1]
    apply spec_bind (check_capacity m _ 8 capacity64)
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · exact native_define m desc ⟨first, last, one, by omega⟩ (by assumption)
    apply spec_bind (check_capacity m _ 16 (by simp))
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · refine wide_define 128#usize 2#usize Inner.B128 (fun _ _ _ h => h) m desc
        ⟨first, last, one, by omega⟩ (by simp; omega)
        (fun _ => by simp only [UsesBackend]; omega) (fun _ => rfl) (fun _ => rfl)
    apply spec_bind (check_capacity m _ 32 (by simp))
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · refine wide_define 256#usize 4#usize Inner.B256 (fun _ _ _ h => h) m desc
        ⟨first, last, one, by omega⟩ (by simp; omega)
        (fun _ => by simp only [UsesBackend]; omega) (fun _ => rfl) (fun _ => rfl)
    apply spec_bind (check_capacity m _ 64 (by simp))
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · refine wide_define 512#usize 8#usize Inner.B512 (fun _ _ _ h => h) m desc
        ⟨first, last, one, by omega⟩ (by simp; omega)
        (fun _ => by simp only [UsesBackend]; omega) (fun _ => rfl) (fun _ => rfl)
    apply spec_bind (check_capacity m _ 128 (by simp))
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · refine wide_define 1024#usize 16#usize Inner.B1024 (fun _ _ _ h => h) m desc
        ⟨first, last, one, by omega⟩ (by simp; omega)
        (fun _ => by simp only [UsesBackend]; omega) (fun _ => rfl) (fun _ => rfl)
    apply spec_bind (check_capacity m _ 256 (by simp))
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · refine wide_define 2048#usize 32#usize Inner.B2048 (fun _ _ _ h => h) m desc
        ⟨first, last, one, by omega⟩ (by simp; omega)
        (fun _ => by simp only [UsesBackend]; omega) (fun _ => rfl) (fun _ => rfl)
    apply spec_bind (check_capacity m _ 512 (by simp))
    intro width hw
    rw [if_congr hw rfl rfl]
    split
    · refine wide_define 4096#usize 64#usize Inner.B4096 (fun _ _ _ h => h) m desc
        ⟨first, last, one, by omega⟩ (by simp; omega)
        (fun _ => by simp only [UsesBackend]; omega) (fun _ => rfl) (fun _ => rfl)
    have bad : ¬ ModulusAccepted m.val 512 := fun valid => by
      have := valid.2.2.2
      omega
    simp [spec_ok, DefinitionResult, bad]

end FieldTowerVerification
