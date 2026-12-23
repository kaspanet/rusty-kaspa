import TowerLaws

namespace TowerSpec

universe u

variable {S : Type u} [Lean.Grind.CommRing S]

/-- Apply low-first coefficients to a consecutive window of a sequence. -/
def weight {S : Type u} [Lean.Grind.CommRing S] (coeffs : List S) (u : Nat → S) (n : Nat) : S :=
  match coeffs with
  | [] => 0
  | c :: cs => c * u n + weight cs u (n + 1)

def Follows (r : List S) (u : Nat → S) : Prop :=
  ∀ n, u (n + r.length) = weight r u n

theorem weight_congr (coeffs : List S) (u v : Nat → S) (n : Nat)
    (h : ∀ i, i < coeffs.length → u (n + i) = v (n + i)) :
    weight coeffs u n = weight coeffs v n := by
  induction coeffs generalizing n with
  | nil => rfl
  | cons c cs ih =>
    have hhead : u n = v n := by simpa using h 0 (by simp)
    have htail : weight cs u (n + 1) = weight cs v (n + 1) := by
      apply ih
      intro i hi
      rw [show n + 1 + i = n + (i + 1) by omega]
      exact h (i + 1) (by simpa using hi)
    simp only [weight, hhead, htail]

private def extendRecurrence (r seed : List S) (n : Nat) : S :=
  if n < r.length then
    seed[n]?.getD 0
  else
    weight r (fun i => if _hi : i < n then extendRecurrence r seed i else 0) (n - r.length)
termination_by n
decreasing_by exact _hi

private theorem extendRecurrence_seed (r seed : List S) (n : Nat) (hn : n < r.length) :
    extendRecurrence r seed n = seed[n]?.getD 0 := by
  rw [extendRecurrence]
  simp [hn]

private theorem extendRecurrence_follows (r seed : List S) :
    Follows r (extendRecurrence r seed) := by
  intro n
  rw [extendRecurrence]
  have hstart : n + r.length - r.length = n := by omega
  have hbound : ¬ n + r.length < r.length := by omega
  simp only [hbound, hstart, ite_false]
  apply weight_congr
  intro i hi
  have previous : n + i < n + r.length := by omega
  simp [previous]

/-- A fixed-length prefix extends to a sequence satisfying the monic recurrence. -/
theorem exists_follows_prefix (r seed : List S) (h : seed.length = r.length) :
    ∃ u : Nat → S, Follows r u ∧ ∀ (i : Nat) (hi : i < seed.length), u i = seed[i] := by
  refine ⟨extendRecurrence r seed, extendRecurrence_follows r seed, ?_⟩
  intro i hi
  rw [extendRecurrence_seed r seed i (h ▸ hi)]
  have present : seed[i]? = some seed[i] := List.getElem?_eq_some_iff.mpr ⟨hi, rfl⟩
  simp [present]

private def basis (i j : Nat) : S := if j = i then 1 else 0

private theorem weight_basis_after (coeffs : List S) (i n : Nat) (h : i < n) :
    weight coeffs (basis i) n = 0 := by
  induction coeffs generalizing n with
  | nil => rfl
  | cons c cs ih =>
    have different : n ≠ i := by omega
    simp [weight, basis, different, ih (n + 1) (by omega),
      Lean.Grind.Semiring.mul_zero, Lean.Grind.AddCommMonoid.zero_add]

private theorem weight_basis_coeff (coeffs : List S) (n i : Nat) :
    weight coeffs (basis (n + i)) n = TowerLaws.coeff coeffs i := by
  induction coeffs generalizing n i with
  | nil => simp [weight, TowerLaws.coeff]
  | cons c cs ih =>
    cases i with
    | zero =>
      have noneAbove : weight cs (basis n) (n + 1) = 0 := weight_basis_after cs n (n + 1) (by omega)
      simp [weight, basis, noneAbove, TowerLaws.coeff,
        Lean.Grind.Semiring.mul_one, Lean.Grind.Semiring.add_zero]
    | succ i =>
      have first : (basis (n + (i + 1)) n : S) = 0 := by
        simp [basis]
      rw [weight, first, Lean.Grind.Semiring.mul_zero, Lean.Grind.AddCommMonoid.zero_add]
      rw [show n + (i + 1) = n + 1 + i by omega, ih]
      rfl

/-- Sequences satisfying the recurrence separate coefficient lists of length k. -/
theorem weight_separates {S : Type u} [Lean.Grind.CommRing S]
    (r a b : List S) (ha : a.length = r.length) (hb : b.length = r.length)
    (h : ∀ u : Nat → S, Follows r u → weight a u 0 = weight b u 0) : a = b := by
  apply List.ext_getElem (ha.trans hb.symm)
  intro i hiA hiB
  let seed := (List.range r.length).map (basis i : Nat → S)
  have prefixLength : seed.length = r.length := by simp [seed]
  obtain ⟨u, follows, initial⟩ := exists_follows_prefix r seed prefixLength
  have basisInitial (j : Nat) (hj : j < r.length) : u j = basis i j := by
    rw [initial j (prefixLength ▸ hj)]
    simp [seed]
  have evalA : weight a u 0 = weight a (basis i) 0 :=
    weight_congr a u (basis i) 0 (fun j hj => by simpa using basisInitial j (ha ▸ hj))
  have evalB : weight b u 0 = weight b (basis i) 0 :=
    weight_congr b u (basis i) 0 (fun j hj => by simpa using basisInitial j (hb ▸ hj))
  have equation := h u follows
  rw [evalA, evalB] at equation
  have evalBasisA : weight a (basis i) 0 = TowerLaws.coeff a i := by
    simpa using weight_basis_coeff a 0 i
  have evalBasisB : weight b (basis i) 0 = TowerLaws.coeff b i := by
    simpa using weight_basis_coeff b 0 i
  rw [evalBasisA, evalBasisB] at equation
  have getA : a[i]? = some a[i] := List.getElem?_eq_some_iff.mpr ⟨hiA, rfl⟩
  have getB : b[i]? = some b[i] := List.getElem?_eq_some_iff.mpr ⟨hiB, rfl⟩
  simpa [TowerLaws.coeff, getA, getB] using equation

end TowerSpec

#print axioms TowerSpec.exists_follows_prefix
#print axioms TowerSpec.weight_separates
