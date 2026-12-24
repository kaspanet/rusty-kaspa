import Lean

namespace TowerSpec

universe u
variable {R : Type u} [Zero R] [DecidableEq R]

/-- Retain every block with a nonzero coefficient, together with its original index. -/
def sparse (coeffs : List (List R)) : List (Nat × List R) :=
  (coeffs.zipIdx.filter (fun p => p.1.any (fun x => decide (x ≠ 0)))).map Prod.swap

theorem sparse_mem_iff {coeffs : List (List R)} {i : Nat} {c : List R} :
    (i, c) ∈ sparse coeffs ↔ coeffs[i]? = some c ∧ ∃ x ∈ c, x ≠ 0 := by
  unfold sparse
  constructor
  · intro h
    obtain ⟨⟨coeff, index⟩, hmem, hpair⟩ := List.mem_map.mp h
    simp only [Prod.swap, Prod.mk.injEq] at hpair
    obtain ⟨rfl, rfl⟩ := hpair
    obtain ⟨hcoeff, hnonzero⟩ := List.mem_filter.mp hmem
    exact ⟨List.mk_mem_zipIdx_iff_getElem?.mp hcoeff, by simpa using hnonzero⟩
  · rintro ⟨hcoeff, hnonzero⟩
    exact List.mem_map.mpr ⟨(c, i),
      List.mem_filter.mpr ⟨List.mk_mem_zipIdx_iff_getElem?.mpr hcoeff, by simpa using hnonzero⟩, rfl⟩

theorem sparse_lt {coeffs : List (List R)} {i : Nat} {c : List R}
    (h : (i, c) ∈ sparse coeffs) : i < coeffs.length := by
  obtain ⟨hi, _⟩ := List.getElem?_eq_some_iff.mp (sparse_mem_iff.mp h).1
  exact hi

private theorem zipIdx_sorted {A : Type u} (xs : List A) (start : Nat) :
    (xs.zipIdx start).Pairwise (fun a b => a.2 < b.2) := by
  induction xs generalizing start with
  | nil => simp
  | cons x xs ih =>
    rw [List.zipIdx_cons, List.pairwise_cons]
    exact ⟨fun _ h => List.le_snd_of_mem_zipIdx h, ih (start + 1)⟩

/-- Strictly increasing indices preserve the order of the descriptor. -/
theorem sparse_sorted (coeffs : List (List R)) :
    (sparse coeffs).Pairwise (fun a b => a.1 < b.1) := by
  exact ((zipIdx_sorted coeffs 0).filter _).map Prod.swap (fun _ _ h => h)

theorem sparse_unique (coeffs : List (List R)) :
    ((sparse coeffs).map Prod.fst).Nodup :=
  (sparse_sorted coeffs).map Prod.fst (fun _ _ h => Nat.ne_of_lt h)

/-- A missing block represents a zero block of the coefficient width. -/
def sparseLookup (width : Nat) (entries : List (Nat × List R)) (i : Nat) : List R :=
  ((entries.find? (fun p => p.1 == i)).map Prod.snd).getD (List.replicate width 0)

theorem sparse_lookup {coeffs : List (List R)} {width i : Nat} {c : List R}
    (hwidth : ∀ coeff ∈ coeffs, coeff.length = width) (hcoeff : coeffs[i]? = some c) :
    sparseLookup width (sparse coeffs) i = c := by
  cases hfind : (sparse coeffs).find? (fun p => p.1 == i) with
  | none =>
    have hzero : c = List.replicate width 0 := by
      apply List.eq_replicate_iff.mpr
      refine ⟨hwidth c (List.mem_of_getElem? hcoeff), ?_⟩
      intro x hx
      by_cases he : x = 0
      · exact he
      · have hm := sparse_mem_iff.mpr ⟨hcoeff, x, hx, he⟩
        exact False.elim (List.find?_eq_none.mp hfind (i, c) hm (by simp))
    simpa [sparseLookup, hfind] using hzero.symm
  | some entry =>
    obtain ⟨j, coeff⟩ := entry
    have hj : j = i := by simpa using List.find?_some hfind
    subst j
    have hfound := (sparse_mem_iff.mp (List.mem_of_find?_eq_some hfind)).1
    have heq : coeff = c := Option.some.inj (hfound.symm.trans hcoeff)
    simpa [sparseLookup, hfind] using heq

theorem sparse_reconstruct (coeffs : List (List R)) (width : Nat)
    (hwidth : ∀ coeff ∈ coeffs, coeff.length = width) :
    (List.range coeffs.length).map (sparseLookup width (sparse coeffs)) = coeffs := by
  apply List.ext_getElem
  · simp
  · intro i _ hi
    rw [List.getElem_map, List.getElem_range]
    exact sparse_lookup hwidth (List.getElem?_eq_some_iff.mpr ⟨hi, rfl⟩)

end TowerSpec

#print axioms TowerSpec.sparse_mem_iff
#print axioms TowerSpec.sparse_lt
#print axioms TowerSpec.sparse_sorted
#print axioms TowerSpec.sparse_unique
#print axioms TowerSpec.sparse_lookup
#print axioms TowerSpec.sparse_reconstruct
