module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

def usizeVal (bits : BitVec 128) : Val :=
  .scalar ⟨.isize, false, bits⟩

def query (m k i : BitVec 128) : Query :=
  { args := [usizeVal m, usizeVal k, usizeVal i] }

def returned (bits : BitVec 128) : TerminalOut :=
  .returned ⟨usizeVal bits, ⟨[]⟩⟩

noncomputable def correct (program : Program) : Prop :=
  ∀ (m k i : BitVec 128),
    m.toNat < 2^64 → k.toNat ≤ m.toNat → i.toNat < k.toNat →
    let result := (m.toNat - k.toNat) + i.toNat
    let expected := returned (BitVec.ofNat 128 result)
    let call := query m k i
    result < m.toNat ∧
    SatisfiesPost program call (fun outcome => outcome = expected) ∧
    (¬ Diverges program call) ∧ Behavior program call expected

noncomputable def specs : Specs := ⟨fun _ _ => True, correct⟩

end Spec
end
