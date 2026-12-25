import CodecRefinement
import DescriptorSparse
import LevelProof
import TowerShape
import VectorProofs

namespace FieldTowerVerification

open Aeneas Aeneas.Std Aeneas.Std.WP
open TowerSpec

universe u v w
variable {B : Type u} {E : Type v} {R : Type w} {P : E → Prop}
    [Lean.Grind.CommRing R] [DecidableEq R]

private theorem cast_degree_spec (byte : U8) :
    lift (UScalar.cast .Usize byte) ⦃ k => k.val = byte.val ⦄ := by
  simp [lift]

private theorem take_body_length (rest bytes : Nat) (hrest : rest < Usize.max) :
    rest < min Usize.max bytes ↔ rest < bytes := by omega

private theorem product_count_fits : (255 * 255 + 255 * 255 : Nat) ≤ Usize.max := by
  rcases Usize.bounds_eq with h | h
  · rw [h, U32.max_eq]; decide
  · rw [h, U64.max_eq]; decide

private theorem cast_product_count (n : Usize) : (UScalar.cast .U128 n).val = n.val := by
  apply UScalar.cast_val_mod_pow_greater_numBits_eq
  rw [UScalarTy.Usize_numBits_eq, UScalarTy.U128_numBits_eq]
  exact Nat.le_trans System.Platform.numBits_le (by decide)

private theorem resize_length_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (arith : CanonicalArithmetic base b repr P) (lhs : alloc.vec.Vec E)
    (degree : Usize) (zero : E) (hzero : repr zero = 0) (hsize : lhs.val.length ≤ degree.val) (validZero : P zero) :
    alloc.vec.Vec.resize base.corecloneCloneInst lhs degree zero ⦃ buf =>
      buf.val.length = degree.val ⦄ := by
  apply spec_mono (resize_zero_spec base b repr arith lhs degree zero hsize hzero validZero)
  intro buf hbuf
  have hlen := congrArg List.length hbuf
  simp only [List.length_map, List.length_append, List.length_replicate] at hlen
  omega

private theorem sparse_length_le (coeffs : List (List R)) : (sparse coeffs).length ≤ coeffs.length := by
  unfold sparse
  rw [List.length_map, ← List.length_zipIdx (l := coeffs) (i := 0)]
  exact List.length_filter_le ..

private theorem new_loop_matches_spec (base : FieldTower.Base B E) (b : B)
    (repr : E → R) (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (arith : CanonicalArithmetic base b repr P) (desc : Slice U8) (lower : Tower R)
    (levels : alloc.vec.Vec (Usize × alloc.vec.Vec (Usize × alloc.vec.Vec E)))
    (index : alloc.vec.Vec FieldTower.LevelIndex) (lhs : alloc.vec.Vec E)
    (zero : E) (width degree : Usize) (products : U128)
    (hzero : repr zero = 0) (validZero : P zero) (hwidth : width.val = codec.width)
    (hvalid : lower.Valid) (hdegree : degree.val = lower.width)
    (hlevels : levels.val.map (fun (k, terms) => (k.val, representedTerms repr terms)) = levelsOf lower)
    (validLevels : ValidLevels P levels.val)
    (hindex : representedIndex index = indicesOf codec.width lower) (hproducts : products.val = productsAt lower)
    (hdegreeMax : lower.width ≤ 256) (hbytes : lower.width * codec.width ≤ Usize.max)
    (hbuf : lhs.val.length ≤ degree.val)
    (hroom : levels.val.length + desc.val.length ≤ Usize.max)
    (hindexRoom : index.val.length + desc.val.length ≤ Usize.max) :
    FieldTower.Tower.new_loop base base.corecloneCloneInst base.corecmpPartialEqInst
      b desc levels index lhs zero width degree products ⦃ result =>
        DescriptorResult b repr codec.width P (parseDescriptorFrom codec 256 lower desc.val) result ⦄ := by
  have hpos : 0 < degree.val := by rw [hdegree]; exact Tower.width_pos hvalid
  rw [FieldTower.Tower.new_loop.eq_1]
  apply spec_bind (core.slice.Slice.is_empty_spec desc)
  intro empty hempty
  cases hdesc : desc.val with
  | nil =>
    have ht : empty = true := by simpa [hdesc] using hempty
    rw [ite_eq_left ht, parseDescriptorFrom]
    apply spec_bind (arith.clone zero validZero)
    rintro z ⟨validZ, hz⟩
    apply spec_bind (resize_length_spec base b repr arith lhs degree z (hz.trans hzero) hbuf validZ)
    intro left hleft
    apply spec_bind (Usize.sub_spec (x := degree) (y := 1#usize) (by
      simpa using (show 1 ≤ degree.val by omega)))
    intro scratchSize hscratchSize
    apply spec_bind (repeat_repr_spec base b repr arith z scratchSize validZ)
    intro scratch hscratch
    apply spec_bind (repeat_repr_spec base b repr arith z degree validZ)
    intro right hright
    apply spec_bind (repeat_repr_spec base b repr arith zero degree validZero)
    intro resultVec hresultVec
    apply (spec_ok _).mpr
    refine ⟨lower, rfl, rfl, hwidth, hlevels, hindex, hvalid, hdegreeMax, hbytes, ?_, validLevels⟩
    have hs : scratchSize.val = lower.width - 1 := by simpa [hdegree] using hscratchSize.1
    exact ⟨hleft.trans hdegree, hright.2.trans hdegree, hresultVec.2.trans hdegree, hscratch.2.trans hs⟩
  | cons kByte restBytes =>
    have hlenDesc : desc.val.length = restBytes.length + 1 := by simp [hdesc]
    have hf : empty = false := by simpa [hdesc] using hempty
    simp only [hf, Bool.false_eq_true, ite_false]
    apply spec_bind (Slice.index_usize_spec desc (0#usize) (by simpa using (show 0 < desc.val.length by omega)))
    intro byte hbyte
    have hbyte' : byte = kByte := by simpa [hdesc] using hbyte
    rw [hbyte']
    apply spec_bind (cast_degree_spec kByte)
    intro k hk
    rw [Slice.index_SliceIndexRangeFromUsizeSliceInst]
    apply spec_bind (core.slice.index.SliceIndexRangeFromUsizeSlice.index.step_spec
      ⟨1#usize⟩ desc (by simpa using (show 1 ≤ desc.val.length by omega)))
    intro rest ⟨hrest, _⟩
    have hrest' : rest.val = restBytes := by simpa [hdesc] using hrest
    have hlenRest : rest.val.length = restBytes.length := congrArg List.length hrest'
    have hsizeRest : restBytes.length < Usize.max := by omega
    simp only [lift, Aeneas.Std.bind_ok]
    have hchecked := Usize.checked_mul_bv_spec degree k
    cases hm : Usize.checked_mul degree k with
    | none =>
      rw [hm] at hchecked
      have hoverflow : Usize.max < kByte.val * lower.width := by
        simpa [hdegree, hk, Nat.mul_comm] using hchecked
      have hlimit : 256 ≤ Usize.max := Nat.le_trans (by decide) product_count_fits
      apply (spec_ok _).mpr
      simp [DescriptorResult, parseDescriptorFrom, Nat.lt_of_le_of_lt hlimit hoverflow]
    | some next =>
      rw [hm] at hchecked
      dsimp only
      have hnext : next.val = kByte.val * lower.width := by
        simpa [hdegree, hk, Nat.mul_comm] using hchecked.2.1
      have hmax : FieldTower.MAX_DEGREE.val = 256 := by rw [FieldTower.MAX_DEGREE]; scalar_tac
      by_cases hover : 256 < kByte.val * lower.width
      · have h : FieldTower.MAX_DEGREE < next := by
          change FieldTower.MAX_DEGREE.val < next.val
          rwa [hmax, hnext]
        rw [ite_eq_left h]
        apply (spec_ok _).mpr
        simp [DescriptorResult, parseDescriptorFrom, hover]
      · have h : ¬ FieldTower.MAX_DEGREE < next := by
          change ¬ FieldTower.MAX_DEGREE.val < next.val
          rwa [hmax, hnext]
        rw [ite_eq_right h]
        apply spec_bind (saturating_width_spec next width)
        intro len hlen
        have hlen' : len.val = min Usize.max (kByte.val * lower.width * codec.width) := by
          simpa only [hnext, hwidth] using hlen
        have hmalformed : rest.len < len ↔ restBytes.length < kByte.val * lower.width * codec.width := by
          change rest.len.val < len.val ↔ _
          rw [Slice.len_val]
          change rest.val.length < len.val ↔ _
          rw [hlenRest, hlen']
          exact take_body_length _ _ hsizeRest
        by_cases hsmall : kByte.val < 2
        · have hs : k < 2#usize := by
            change k.val < (2#usize).val
            simpa [hk] using hsmall
          rw [ite_eq_left hs]
          apply (spec_ok _).mpr
          simp [DescriptorResult, parseDescriptorFrom, hover, hsmall]
        · have hs : ¬ k < 2#usize := by
            change ¬ k.val < (2#usize).val
            simpa [hk] using hsmall
          rw [ite_eq_right hs]
          by_cases hshort : restBytes.length < kByte.val * lower.width * codec.width
          · rw [ite_eq_left (hmalformed.mpr hshort)]
            apply (spec_ok _).mpr
            simp [DescriptorResult, parseDescriptorFrom, hover, hshort]
          · rw [ite_eq_right (fun h => hshort (hmalformed.mp h))]
            have hwidthNext : kByte.val * lower.width * codec.width ≤ Usize.max := by omega
            have hbodyLen : len.val = next.val * codec.width := by
              rw [hlen', hnext, Nat.min_eq_right hwidthNext]
            have hle : len.val ≤ rest.val.length := by rw [hbodyLen, hnext, hlenRest]; omega
            apply spec_bind (core.slice.Slice.split_at.spec rest len hle)
            rintro ⟨rule, tail⟩ ⟨hrule, _, htake, hdrop⟩
            rw [Aeneas.Std.uncurry_apply_pair]
            have htake' : rule.val = restBytes.take (kByte.val * lower.width * codec.width) := by
              rw [htake, hrest', hbodyLen, hnext]
            have hdrop' : tail.val = restBytes.drop (kByte.val * lower.width * codec.width) := by
              rw [hdrop, hrest', hbodyLen, hnext]
            have htailLen : tail.val.length ≤ restBytes.length := by simp [hdrop']
            apply spec_bind (arith.clone zero validZero)
            rintro z ⟨validZ, hz⟩
            have hwidthGrow : degree.val ≤ next.val := by
              rw [hdegree, hnext]
              exact Nat.le_mul_of_pos_left lower.width (by omega)
            apply spec_bind (resize_length_spec base b repr arith lhs next z (hz.trans hzero)
              (hbuf.trans hwidthGrow) validZ)
            intro left hleft
            simp only [alloc.vec.Vec.deref_mut, Aeneas.Std.uncurry_apply_pair]
            have hleftLen : left.slice.val.length = next.val := hleft
            apply spec_bind (decode_matches_codec base b repr codec laws width rule left.slice hwidth
              (by rw [hleftLen, ← hbodyLen]; exact hrule))
            rintro ⟨status, decoded⟩ ⟨hdecodedLen, hdecoded⟩
            rw [Aeneas.Std.uncurry_apply_pair]
            cases status with
            | Err err =>
              change err = .NonCanonicalElement ∧ codec.decodeBytes rule.val = none at hdecoded
              obtain ⟨rfl, hbad⟩ := hdecoded
              apply (spec_ok _).mpr
              simp [DescriptorResult, parseDescriptorFrom, hover, hsmall, hshort, ← htake', hbad]
            | Ok _ =>
              change AllCoeffs P decoded.val ∧ some (decoded.val.map repr) = codec.decodeBytes rule.val at hdecoded
              obtain ⟨validDecoded, hdecoded⟩ := hdecoded
              let nextLeft : alloc.vec.Vec E := ⟨decoded⟩
              have hdecodedLen' : decoded.val.length = next.val := hdecodedLen.trans hleftLen
              have hcoeff' : (decoded.val.map repr).length = kByte.val * lower.width := by
                rw [List.length_map, hdecodedLen', hnext]
              have hderef : nextLeft.deref.val = decoded.val := by
                simp [alloc.vec.Vec.deref, alloc.vec.Vec.val, nextLeft]
              have hcoeff : nextLeft.deref.val.length = kByte.val * degree.val := by
                rw [hderef, hdecodedLen', hnext, hdegree]
              have hk255 : kByte.val ≤ 255 := U8.le_max kByte
              dsimp only
              apply spec_bind (sparse_terms_matches_spec base b repr arith zero hzero validZero degree
                nextLeft.deref kByte.val hpos hcoeff (hderef ▸ validDecoded))
              rintro terms ⟨hterms, validTerms⟩
              let coeffs := blocks lower.width kByte.val (decoded.val.map repr)
              have hterms' : representedTerms repr terms = sparse coeffs := by
                simpa [hdegree, hderef, coeffs] using hterms
              have coeffCount : coeffs.length = kByte.val := blocks_length ..
              have hvalidNext : (Tower.step lower coeffs).Valid :=
                ⟨hvalid, coeffCount ▸ Nat.le_of_not_gt hsmall, coeffCount ▸ hk255, blocks_uniform hcoeff'⟩
              have hnextDegree : next.val = (Tower.step lower coeffs).width := by
                rw [Tower.width, coeffCount, hnext]
              have htermCount : terms.val.length = (sparse coeffs).length := by
                simpa [representedTerms] using congrArg List.length hterms'
              have htermBound : terms.len.val ≤ 255 := by
                rw [alloc.vec.Vec.len_val]
                change terms.val.length ≤ 255
                exact (htermCount.le.trans (sparse_length_le coeffs)).trans (coeffCount ▸ hk255)
              have hkBound : k.val ≤ 255 := hk ▸ hk255
              have hmMax := product_count_fits
              have hk2 : k.val * k.val ≤ 255 * 255 := Nat.mul_le_mul hkBound hkBound
              apply spec_bind (Usize.mul_spec (x := k) (y := k) (by omega))
              intro square hsquare
              apply spec_bind (Usize.sub_spec (x := k) (y := 1#usize) (by
                simpa using (show 1 ≤ k.val by omega)))
              intro highCount hhighCount
              have hhigh : highCount.val = k.val - 1 := by simpa using hhighCount.1
              have hred : highCount.val * terms.len.val ≤ 255 * 255 :=
                Nat.mul_le_mul (by omega) htermBound
              apply spec_bind (Usize.mul_spec (x := highCount) (y := terms.len) (by omega))
              intro reductions hreductions
              apply spec_bind (Usize.add_spec (x := square) (y := reductions) (by omega))
              intro total htotal
              apply spec_bind (saturating_products_spec products (UScalar.cast .U128 total))
              intro nextProducts hnextProducts
              have hnextProducts' : nextProducts.val = productsAt (.step lower coeffs) := by
                rw [productsAt, hnextProducts, hproducts, cast_product_count, htotal, hsquare,
                  hreductions, hhigh, alloc.vec.Vec.len_val]
                change min U128.max (productsAt lower * (k.val * k.val +
                  (k.val - 1) * terms.val.length)) = _
                rw [hk, htermCount, coeffCount]
              apply spec_bind (alloc.vec.Vec.push_spec index ⟨len, next, nextProducts⟩ (by omega))
              intro moreIndex hmoreIndex
              apply spec_bind (alloc.vec.Vec.push_spec levels (k, terms) (by omega))
              intro more hmore
              have hmoreLen : more.val.length = levels.val.length + 1 := by simp [hmore]
              have hmoreIndexLen : moreIndex.val.length = index.val.length + 1 := by simp [hmoreIndex]
              have htable : more.val.map (fun (k, terms) => (k.val, representedTerms repr terms)) =
                  levelsOf (.step lower coeffs) := by
                rw [hmore, List.map_append, hlevels]
                simp [levelsOf, coeffCount, hk, hterms']
              have validMore : ValidLevels P more.val := by
                intro level hl
                rw [hmore] at hl
                rcases List.mem_append.mp hl with hl | hl
                · exact validLevels level hl
                · obtain rfl := List.mem_singleton.mp hl
                  exact validTerms
              have htableIndex : representedIndex moreIndex = indicesOf codec.width (.step lower coeffs) := by
                unfold representedIndex at hindex ⊢
                rw [hmoreIndex, List.map_append, hindex, indicesOf, List.map_singleton,
                  hbodyLen, hnextDegree, hnextProducts']
              have hnextWidth : (Tower.step lower coeffs).width * codec.width ≤ Usize.max := by
                rwa [Tower.width, coeffCount]
              have hnextCap : (Tower.step lower coeffs).width ≤ 256 := by
                rw [Tower.width, coeffCount]
                exact Nat.le_of_not_gt hover
              apply spec_mono (new_loop_matches_spec base b repr codec laws arith tail (.step lower coeffs)
                more moreIndex nextLeft zero width next nextProducts hzero validZero hwidth
                hvalidNext hnextDegree htable validMore htableIndex hnextProducts' hnextCap hnextWidth
                (Nat.le_of_eq hdecodedLen') (by omega) (by omega))
              intro result hresult
              rw [parseDescriptorFrom, ite_eq_right hover,
                ite_eq_right (show ¬ (kByte.val < 2 ∨ restBytes.length < kByte.val * lower.width * codec.width)
                  from fun h => h.elim hsmall hshort), ← htake', ← hdecoded, ← hdrop']
              exact hresult
termination_by desc.val.length
decreasing_by omega

/-- Construction produces the parsed sparse tower, its cache and reusable
buffers. Failure returns the first byte parser error. -/
theorem new_matches_spec (base : FieldTower.Base B E) (b : B) (repr : E → R)
    (codec : CoefficientCodec R) (laws : CanonicalCodec base b repr codec P)
    (arith : CanonicalArithmetic base b repr P) (desc : Slice U8) :
    FieldTower.Tower.new base base.corecloneCloneInst base.corecmpPartialEqInst b desc ⦃ result =>
      DescriptorResult b repr codec.width P (parseDescriptor codec desc.val) result ⦄ := by
  unfold FieldTower.Tower.new
  apply spec_bind arith.zero
  rintro zero ⟨validZero, hzero⟩
  apply spec_bind laws.width
  intro width hwidth
  have hwidthBound : codec.width ≤ Usize.max := by rw [← hwidth]; scalar_tac
  exact new_loop_matches_spec base b repr codec laws arith desc .base _ _ _ zero width 1#usize 1#u128
    hzero validZero hwidth True.intro (by simp [Tower.width]) (by simp [levelsOf]) (by simp [ValidLevels])
    (by simp [representedIndex, indicesOf]) (by simp [productsAt]) (by simp [Tower.width])
    (by simpa [Tower.width] using hwidthBound) (by simp) (by simp) (by simp)

end FieldTowerVerification
