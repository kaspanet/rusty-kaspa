import Lean

namespace FieldTowerVerification

/-- The high coefficients use `(k - 1) * s` scratch slots. The rest of the
parent's `k * s - 1` slots suffice for the child. -/
theorem multiplication_frame_bounds {k s scratch : Nat}
    (hk : 2 ≤ k) (hs : 0 < s) (space : k * s - 1 ≤ scratch) :
    (k - 1) * s + s = k * s ∧ (k - 1) * s ≤ scratch ∧ s - 1 ≤ scratch - (k - 1) * s := by
  have partition : (k - 1) * s + s = k * s := by
    conv => lhs; rhs; rw [← Nat.one_mul s]
    rw [← Nat.add_mul, Nat.sub_add_cancel (by omega)]
  omega

/-- The endpoint of a lower-level input block is within the parent input. -/
theorem multiplication_operand_block_bounds {k s i : Nat} (hi : i < k) :
    i * s ≤ (i + 1) * s ∧ (i + 1) * s ≤ k * s :=
  ⟨Nat.mul_le_mul_right s (by omega), Nat.mul_le_mul_right s (by omega)⟩

/-- Every convolution update fits in the polynomial part of the scratch frame. -/
theorem multiplication_convolution_index_bounds {k s i j c : Nat}
    (hi : i < k) (hj : j < k) (hc : c < s) :
    (i + j) * s + c < (2 * k - 1) * s := by
  have step : (i + j) * s + c < (i + j + 1) * s := by
    rw [Nat.add_mul (i + j) 1, Nat.one_mul]
    omega
  exact Nat.lt_of_lt_of_le step (Nat.mul_le_mul_right s (by omega))

/-- A reduction update stays below the high block, so it cannot overwrite the
coefficient used as its input or any coefficient already discarded. -/
theorem multiplication_reduction_index_bounds {k s m i c : Nat}
    (hm : k ≤ m) (hi : i < k) (hc : c < s) :
    (m - k + i) * s + c < m * s := by
  have step : (m - k + i) * s + c < (m - k + i + 1) * s := by
    rw [Nat.add_mul (m - k + i) 1, Nat.one_mul]
    omega
  exact Nat.lt_of_lt_of_le step (Nat.mul_le_mul_right s (by omega))

end FieldTowerVerification
