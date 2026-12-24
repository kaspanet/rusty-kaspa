import TowerSpec

namespace TowerSpec

universe u
variable {R : Type u}

theorem blocks_length (width count : Nat) (xs : List R) :
    (blocks width count xs).length = count := by
  induction count generalizing xs with
  | zero => rfl
  | succ count ih => simp only [blocks, List.length_cons, ih]

private theorem length_drop_block {width count : Nat} {xs : List R}
    (h : xs.length = (count + 1) * width) :
    (xs.drop width).length = count * width := by
  rw [List.length_drop, h, Nat.succ_mul, Nat.add_sub_cancel]

theorem blocks_flatten {width count : Nat} {xs : List R}
    (h : xs.length = count * width) : (blocks width count xs).flatten = xs := by
  induction count generalizing xs with
  | zero =>
    have empty : xs = [] := List.length_eq_zero_iff.mp (by simpa using h)
    subst xs
    rfl
  | succ count ih =>
    rw [blocks, List.flatten_cons, ih (length_drop_block h), List.take_append_drop]

theorem blocks_uniform {width count : Nat} {xs : List R}
    (h : xs.length = count * width) :
    ∀ block ∈ blocks width count xs, block.length = width := by
  induction count generalizing xs with
  | zero => simp [blocks]
  | succ count ih =>
    intro block member
    simp only [blocks, List.mem_cons] at member
    rcases member with rfl | member
    · apply List.length_take_of_le
      rw [h, Nat.succ_mul]
      exact Nat.le_add_left _ _
    · exact ih (length_drop_block h) block member

theorem blocks_of_flatten {width : Nat} {chunks : List (List R)}
    (h : ∀ block ∈ chunks, block.length = width) :
    blocks width chunks.length chunks.flatten = chunks := by
  induction chunks with
  | nil => rfl
  | cons block chunks ih =>
    have blockWidth : block.length = width := h block (List.mem_cons_self ..)
    have tailWidth : ∀ r ∈ chunks, r.length = width :=
      fun r member => h r (List.mem_cons_of_mem block member)
    have takeBlock : (block ++ chunks.flatten).take width = block :=
      blockWidth ▸ List.take_append_length
    have dropBlock : (block ++ chunks.flatten).drop width = chunks.flatten :=
      blockWidth ▸ List.drop_append_length
    rw [List.length_cons, List.flatten_cons, blocks, takeBlock, dropBlock, ih tailWidth]

theorem blocks_pad [Zero R] {xs : List R} (n : Nat) :
    blocks xs.length (n + 1) (xs ++ List.replicate (n * xs.length) 0) =
      xs :: List.replicate n (List.replicate xs.length 0) := by
  have blockWidths :
      ∀ block ∈ xs :: List.replicate n (List.replicate xs.length (0 : R)),
        block.length = xs.length := by
    intro block member
    rcases List.mem_cons.mp member with rfl | member
    · rfl
    · rw [(List.mem_replicate.mp member).2, List.length_replicate]
  simpa only [List.length_cons, List.length_replicate, List.flatten_cons,
    List.flatten_replicate_replicate] using blocks_of_flatten blockWidths

#print axioms blocks_length
#print axioms blocks_flatten
#print axioms blocks_uniform
#print axioms blocks_of_flatten
#print axioms blocks_pad

end TowerSpec
