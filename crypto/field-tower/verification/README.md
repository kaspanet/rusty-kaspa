# Field tower arithmetic in Lean and Rust

The [field opcodes](../../txscript/src/field.rs) use a [Rust arithmetic kernel](../src/lib.rs). We share one Lean model of the mathematics between two independent checks of the Rust code. [Anneal](https://github.com/google/anneal/blob/anneal-v0.2.0-alpha.19/docs/alpha.md) works with the compiler’s intermediate representation. [Aeneas](aeneas/README.md) translates the generic kernel into Lean functions. **Equivalence of the full Rust multiplication routine to the mathematical product remains open.**

| What was checked | Result |
| --- | --- |
| [Whole tower](#from-a-descriptor-to-a-tower-element) | Lean checked descriptor round-trips, sparse storage, unique level widths, zero padding and coefficient order. |
| [Mathematical product](#why-multiplication-works) | Lean proved the convolution coefficients, the complete descending reduction, multiplication at arbitrary depth and the scalar and quadratic shortcuts. |
| [Normal forms](#why-normal-forms-are-unique) | Every quotient element has exactly one full-width coefficient vector, including over rings with zero divisors. |
| [Anneal reduction index](index/Spec.lean) | Anneal verified termination and the exact result for `i < k ≤ m < 2^64`, with runtime overflow checks off. |
| [Anneal multiplication](../src/lib.rs) | Anneal captured the actual generic routine instantiated over the [mod-17 test backend](../tests/support/mod17.rs), with overflow checks on. The generated proof obligations remain open. |
| [Aeneas multiplication](aeneas/README.md) | Lean proves the checked reduction index, the base case and the [level-one quadratic shortcut](aeneas/README.md#quadratic-shortcut) for arbitrary coefficients, assuming correct base operations. These proofs allow an arbitrary initial accumulator. The general recursive proof is open. |
| [Original and accumulating kernels](compare.rs) | All 24,163,783 tested products matched. Both versions use the same test backend. |

The [crate](../Cargo.toml) uses `core` and `alloc` and has no Cargo dependencies. Txscript provides the [native and `ruint` coefficient implementations](../../txscript/src/field/coefficients.rs), encoding and script pricing. These sit outside the proofs. See the [remaining work](#roadmap-to-a-complete-proof).

## How the optimized kernel works

The [Rust port](../src/lib.rs) adapts [Ori Newman’s implementation](https://github.com/someone235/rusty-kaspa/tree/a18a81d4ea86331b7e060428c1a4cd94c16a2fff/crypto/txscript/src).

The opcode accepts minimally encoded little-endian moduli from 2 through $2^{4096}-1$, including even and composite values. Each base coefficient occupies the full byte width of the modulus. For $p=2$ each coefficient still takes one byte. The [pricing measurements](pricing.md) compare charges based on the selected backend’s capacity in 64-bit limbs with the measured cost of execution. See also the [70-query STWO benchmarks](benchmarks.md).

`Tower::apply` reuses coefficient buffers. For a mixed-width product, the narrower operand scales each matching block of the wider operand. For example, CM31 × QM31 takes two CM31 products. An equal-width call to `Tower::add_product` adds the product to the current output, so recursive calls can accumulate directly into their destination. At the top level, `apply` zeroes the destination first.

Each level of width `n = k*s` stores its high powers in `n-s` slots and leaves `s-1` for its child. One reusable buffer of `n-1` coefficients suffices. The proof target receives the depth explicitly so that Anneal can follow the same descriptor slice through recursive calls. No separate implementation is compiled for verification.

## Reproduce the results

Run either check independently from the repository root. For Aeneas, see the [setup and replay instructions](aeneas/README.md#reproduce). It uses its own Lean 4.36.0 toolchain.

The comparison needs the [extraction commit](https://github.com/michaelsutton/rusty-kaspa/commit/59f4be37e237abba2cb4adf9c627c1003b469d96) in the local Git history. The Anneal runner was tested on x86-64 Linux with Lean 4.35.0 and cargo-anneal 0.2.0-alpha.19.

```sh
cargo install --locked cargo-anneal@0.2.0-alpha.19
cargo anneal setup
# Set LEAN to the Lean 4.35.0 executable if it is not on PATH.
crypto/field-tower/verification/verify.sh
```

For the mathematical proofs alone, run `crypto/field-tower/verification/verify.sh --lean-only` with Lean 4.35.0. This does not need Anneal or Mathlib.

Run the Rust checks independently.

```sh
crypto/field-tower/verification/compare.sh
cargo test --locked --release -p kaspa-field-tower -p kaspa-txscript --lib --tests
```

The [comparison](compare.sh) covers all $17^6 = 24{,}137{,}569$ ordered combinations of two quadratic operands and two reduction coefficients over $\mathbb{F}_{17}$. Another 26,214 deterministic products cover cubic, mixed-level and recursive cases through degree 12. The [comparison script](compare.sh) builds the original iterator-based kernel from Git and compares it with the accumulating kernel in this checkout. Both versions could share a mistake.

## From a descriptor to a tower element

The specification starts **after base coefficients have been decoded**. A degree-$k$ rule contributes $k$ consecutive blocks. Each block has the width of the previous level and represents one coefficient of $r(X)$, starting with the constant term. A layer imposes the relation $X^k = r(X)$. Neither primality nor irreducibility is required.

For example, the [QM31 fixture](../../txscript/src/field.rs) uses $p = 2^{31}-1$.

| Level | Decoded rule | Relation | Width in base coefficients |
| --- | --- | --- | --- |
| Base | — | Arithmetic modulo $p$ | 1 |
| First | `[p-1, 0]` | $i^2 = -1$ | 2 |
| Second | `[2, 1, 0, 0]` | $u^2 = 2+i$ | 4 |

Lean [derives both equations from the decoded descriptor](TowerExamples.lean). At the top level, `[a,b,c,d]` denotes $(a+bi)+(c+di)u$. Promoting `[a,b]` to `[a,b,0,0]` preserves its value.

- [Shape](TowerShape.lean) tracks the per-level degree range 2 through 255, proves width grows at least as $2^{\mathrm{depth}}$ and shows that operand width identifies at most one level of a valid tower. Rust additionally caps the product of the degrees at 256, so at most eight quadratic levels fit. The Lean model also covers larger towers.
- [Blocks](TowerBlocks.lean) and [descriptors](TowerDescriptor.lean) prove that flat, low-first coefficients round-trip through a valid tower. [Sparse storage](TowerSparse.lean) keeps strictly increasing, in-range indices and recovers every omitted zero block.
- [Evaluation](TowerModel.lean) interprets each layer over an arbitrary commutative target ring satisfying all the relations. Padding with zeros preserves evaluation across any number of levels.
- [The quotient](TowerQuotient.lean) identifies two expressions when they agree in every such model. This includes models in extension rings, so the generators need not be roots in the base ring. [Encoding](TowerEncoding.lean) connects flat vectors to expressions in this quotient.

The [worked examples](TowerExamples.lean) also use a reducible relation over integers modulo 9. Setting $x=3$ and $y=2$ satisfies $x^2=0$ and $y^2=1+x$. The vector `[1,2,3,4]` evaluates to 1 in that model. Reversing it gives 5. This checks that coefficient order matters even when the base has zero divisors.

## Why multiplication works

The main theorem is [`Tower.multiply_correct`](TowerProduct.lean). For every valid tower and every pair of [full-width inputs](TowerElements.lean), the recursive Lean algorithm returns a full-width result representing their product in the quotient. This is the [`CorrectProduct` specification](TowerEncoding.lean). Shorter operands are padded before applying this theorem.

1. **Convolution.** At a layer of degree $k$, [`convolution_coeff`](TowerConvolution.lean) proves that coefficient $m$ collects precisely the products with $i+j=m$. The unreduced result has $2k-1$ slots.
2. **Descending reduction.** The relation $X^k=r(X)$ moves a high term $c_m X^m$ to $c_m X^{m-k}r(X)$. Every destination is below $m$. The [single-step identity](TowerLaws.lean) extends to [the full loop](TowerReduction.lean), which records a quotient $Q$ and returns a remainder $D$ of width $k$. At every evaluation point the identity is $AB=D+Q(X^k-r(X))$.
3. **Recursion.** Each coefficient at this layer is itself a lower-level element. The induction hypothesis justifies its multiplication. In every model of the tower the modulus term vanishes, so the remainder represents the product.

The [shortcut proofs](TowerShortcuts.lean) cover coefficient-wise scaling and direct reduction at the first quadratic level. The [modulo-17 fixture](../tests/tower.rs) also computes `[0,0,0,1]` squared as `[3,3,0,0]` in Lean.

## Why normal forms are unique

[`Tower.exists_element`](TowerNormalForm.lean) proves that every expression in the quotient has a representative of the stated width. The [bounded remainder lemma](TowerRemainder.lean) shows that two degree-bounded polynomials whose difference is a formal multiple of the monic modulus agree coefficient by coefficient.

Why is the representative unique even over rings with zero divisors? Equality in our quotient means equality in **every** compatible model. To distinguish two coefficient vectors, it suffices to build one model that separates them.

For a monic relation $X^k=r(X)$, take sequences satisfying $u_{n+k}=\sum_{i<k}r_i u_{n+i}$. The [recurrence proof](TowerRecurrence.lean) shows that the first $k$ entries can be chosen freely. The [shift operator](TowerOperators.lean) moves every entry one place and satisfies the same monic relation on these sequences. Applying a polynomial in the shift to a sequence whose initial values have a single 1 picks out one coefficient at position zero.

This gives a [separating extension](TowerExtension.lean) for each layer. [Induction over the tower](TowerUnique.lean) then shows that two full-width vectors representing the same element agree at every position. The proof needs no assumption that nonzero coefficients are invertible.

As a result, [`Tower.correctProduct_iff_eq_multiply`](TowerUnique.lean) characterizes the result uniquely. Both shortcuts return exactly the same coefficient lists as general multiplication.

## What remains between Lean and Rust

The mathematical algorithm uses dense coefficient lists and unbounded natural numbers. The Rust implementation uses sparse updates, slices, scratch storage and machine integers. The `Tower*.lean` files are standalone proofs written for this project. They run without Anneal.

For the [selected Rust helper](index/request.json), Anneal generates a Lean representation of the captured Rust code and the claim to check. The repository supplies the [specification](index/Spec.lean) and [proof](index/Proof.lean). Connecting the full Rust implementation to the mathematical product theorem is a separate proof obligation.

The selected proof shows that the actual Rust `reduction_index` returns the natural number `m - k + i`, strictly below `m`, under the stated bounds. The selected run verified one of 23 Rust bodies and replayed 3,116 declarations with no proof placeholders. It relies on Anneal’s pinned compiler capture and experimental MIR semantics.

The [request](index/request.json) uses the scalar profile with runtime overflow checks **off**. The workspace release profile enables them. Lean separately proves both intermediate values fit in 64 bits under the same bounds. Verifying the checked build and showing that every call supplies valid inputs remain open.

## Roadmap to a complete proof

The checklist separates the mathematical proof from the link to compiled Rust and the rest of the opcode implementation.

### 1. Close the multiplication proof

- [ ] **Match the release build.** Replay the [index proof](index/Proof.lean) with Profile v2, overflow checks enabled and the actual target and panic configuration. Show that valid inputs cannot trigger either overflow assertion. Keep the current result labeled separately until then.
- [x] **Specify a whole tower.** [Model the relations](#from-a-descriptor-to-a-tower-element), coefficient order, padding and sparse reduction terms for arbitrary finite depth. Prove the invariants for decoded descriptors.
- [x] **Prove uniqueness of normal forms.** [Prove that every quotient element has exactly one full-width coefficient vector](#why-normal-forms-are-unique).
- [x] **Prove the mathematical loops.** [Prove convolution, descending reduction and recursive multiplication](#why-multiplication-works) for arbitrary valid towers.
- [ ] **Discharge the Rust preconditions.** Derive `i < k ≤ m` from the actual loops and descriptors. Prove recursive calls decrease the level, every offset and slice fits, scratch space suffices, and every output coefficient is initialized. Include the scalar and quadratic shortcuts.
- [ ] **Connect the generic Aeneas translation to the model.** [Prove the remaining branches](aeneas/README.md#remaining-work) against the shared mathematical specification.
- [ ] **Connect Anneal’s MIR to the model.** Replace the open Profile v2 goals with a proof that the captured `add_product` terminates and writes exactly the specified result. Start with Mod17. Include a negative control where changing one destination index makes verification fail.

### 2. Cover the production opcode

- [ ] **Replace the test backend assumption.** State the required laws for `Base` and prove them for the native and `ruint` adapters at every supported width, or itemize any remaining trusted library assumptions. Show that the generic code uses only those laws. A proof for Mod17 alone cannot establish this.
- [ ] **Cover the public API.** Connect descriptor parsing, canonical encoding, mixed-level promotion, addition, subtraction and multiplication to [txscript](../../txscript/src/field.rs). Check that malformed inputs return the specified errors without panics on every supported target.
- [ ] **Check resource bounds separately.** Bound allocation, recursion and operation counts for accepted inputs, including sparse and dense descriptors. Compare the bounds with the charged units. Validate the pricing constants with repeatable benchmarks on supported platforms.
- [ ] **Make the evidence reproducible.** Pin compiler and proof toolchains in CI. Run both scripts, the Rust suite and the STWO fixture from a clean checkout. Record the source revision, target, flags, selected bodies and assumptions with each receipt. Fail on unexpected coverage loss, added assumptions or proof placeholders.

## Inspect the open multiplication goals

This optional diagnostic appends the test backend to an unchanged copy of the library. It selects `Tower::<Mod17, u8>::add_product` and keeps runtime overflow checks enabled. **Expect a nonzero exit** after capture because the generated Profile v2 proof template has open goals.

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/client/src"
cp crypto/field-tower/Cargo.toml "$tmp/client/"
cat crypto/field-tower/src/lib.rs crypto/field-tower/tests/support/mod17.rs > "$tmp/client/src/lib.rs"
cargo anneal init --manifest-path "$tmp/client/Cargo.toml" --profile v2 --proof-dir "$tmp/proof"
cargo anneal verify --manifest-path "$tmp/client/Cargo.toml" --overflow-checks \
  --instantiate '{"path":"Tower::<B, E>::add_product","args":["Mod17","u8"]}' \
  --proof-dir "$tmp/proof" --artifacts "$tmp/artifacts"
```

Inspect `$tmp/artifacts/capture/Captured.lean` for seven captured bodies. These are the accumulator, destination selection, reduction index and the Mod17 implementations of zero, addition, multiplication and multiply-accumulate. This capture uses the default `add_mul` implementation. It does not cover the native override.
