import TowerModel

namespace TowerSpec

universe u

/-- A monic relation of degree at least two admits a root in a ring extension
where evaluation distinguishes coefficient lists of that degree. -/
def HasMonicExtensions : Prop :=
  ∀ (S : Type u) [Lean.Grind.CommRing S] (r : List S), 2 ≤ r.length →
    ∃ (T : Type u) (_inst : Lean.Grind.CommRing T) (j : RingMap S T) (y : T),
      y ^ r.length = TowerLaws.evalFrom y 0 (r.map j.toFun) ∧
        ∀ a b : List S, a.length = r.length → b.length = r.length →
          TowerLaws.evalFrom y 0 (a.map j.toFun) =
            TowerLaws.evalFrom y 0 (b.map j.toFun) → a = b

end TowerSpec
