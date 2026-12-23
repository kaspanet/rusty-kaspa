# Field tower arithmetic in Lean and Rust

This experiment checks the arithmetic behind [the field opcodes](../../txscript/src/field.rs) in two ways. Lean specifies a complete tower over an arbitrary commutative ring and proves selected laws about it. [Google Anneal](https://github.com/google/anneal/blob/anneal-v0.2.0-alpha.19/docs/alpha.md) connects a proof to the Rust compiler’s intermediate representation (MIR) for **one helper**. The full recursive multiplication routine still needs a proof.

| What was checked | Result |
| --- | --- |
| [Whole tower](#from-a-descriptor-to-a-tower-element) | Lean checked descriptor round-trips, sparse storage, unique level widths, zero padding and coefficient order. |
| [Algebra](TowerLaws.lean) | Lean proved both scalar multiplication paths, the degree bound, the quadratic shortcut and one descending reduction step for arbitrary degree. |
| [Rust reduction index](index/Spec.lean) | Anneal verified termination and the exact result for `i < k ≤ m < 2^64`, with runtime overflow checks off. |
| [Recursive multiplication](../src/lib.rs) | Anneal captured the actual generic routine instantiated over the [mod-17 test backend](../tests/support/mod17.rs), with overflow checks on. The generated proof obligations remain open. |
| [Iterator and indexed implementations](compare.rs) | All 24,163,783 tested products matched. Both versions use the same test backend. |

The [crate](../Cargo.toml) uses `core` and `alloc` and has no Cargo dependencies. Txscript provides Montgomery arithmetic, coefficient encoding and script pricing. These sit outside the proofs. See the [remaining work](#roadmap-to-a-complete-proof).

## Reproduce the results

Run the commands below from the repository root. The comparison needs the [extraction commit](https://github.com/michaelsutton/rusty-kaspa/commit/59f4be37e237abba2cb4adf9c627c1003b469d96) in the local Git history. The proof runner was tested on x86-64 Linux with Lean 4.35.0 and cargo-anneal 0.2.0-alpha.19.

```sh
cargo install --locked cargo-anneal@0.2.0-alpha.19
cargo anneal setup
# Set LEAN to the Lean 4.35.0 executable if it is not on PATH.
crypto/field-math/verification/verify.sh
```

For the mathematical specification alone, run `crypto/field-math/verification/verify.sh --lean-only` with Lean 4.35.0. This does not need Anneal or Mathlib.

Run the Rust checks independently.

```sh
crypto/field-math/verification/compare.sh
cargo test --locked --release -p kaspa-field-math -p kaspa-txscript --lib --tests
```

The [comparison](compare.sh) covers all $17^6 = 24{,}137{,}569$ ordered combinations of two quadratic operands and two reduction coefficients over $\mathbb{F}_{17}$. Another 26,214 deterministic products cover cubic, mixed-level and recursive cases through degree 12. This checks that the [loop rewrite](https://github.com/michaelsutton/rusty-kaspa/commit/340b172bcae089b0c249202cb7bb0975f9000762) preserves the tested behavior. Both versions could share a mistake.

## From a descriptor to a tower element

The specification starts **after base coefficients have been decoded**. A degree-$k$ rule contributes $k$ consecutive blocks. Each block has the width of the previous level and represents one coefficient of $r(X)$, starting with the constant term. A layer imposes the relation $X^k = r(X)$. Neither primality nor irreducibility is required.

For example, the [QM31 fixture](../../txscript/src/field.rs) uses $p = 2^{31}-1$.

| Level | Decoded rule | Relation | Width in base coefficients |
| --- | --- | --- | --- |
| Base | — | Arithmetic modulo $p$ | 1 |
| First | `[p-1, 0]` | $i^2 = -1$ | 2 |
| Second | `[2, 1, 0, 0]` | $u^2 = 2+i$ | 4 |

Lean [derives both equations from the decoded descriptor](TowerExamples.lean). At the top level, `[a,b,c,d]` denotes $(a+bi)+(c+di)u$. Promoting `[a,b]` to `[a,b,0,0]` preserves its value.

- [Shape](TowerShape.lean) tracks the degree range 2 through 255, proves width grows at least as $2^{\mathrm{depth}}$ and shows that operand width identifies at most one level of a valid tower.
- [Blocks](TowerBlocks.lean) and [descriptors](TowerDescriptor.lean) prove that flat, low-first coefficients round-trip through a valid tower. [Sparse storage](TowerSparse.lean) keeps strictly increasing, in-range indices and recovers every omitted zero block.
- [Evaluation](TowerModel.lean) interprets each layer over an arbitrary commutative target ring satisfying all the relations. Padding with zeros preserves evaluation across any number of levels.
- [The quotient](TowerQuotient.lean) identifies two expressions when they agree in every such model. This includes models in extension rings, so the generators need not be roots in the base ring. [Encoding](TowerEncoding.lean) connects flat vectors to expressions in this quotient.

The [worked examples](TowerExamples.lean) also use a reducible relation over integers modulo 9. Setting $x=3$ and $y=2$ satisfies $x^2=0$ and $y^2=1+x$. The vector `[1,2,3,4]` evaluates to 1 in that model. Reversing it gives 5. This checks that coefficient order matters even when the base has zero divisors.

The next loop proof has an explicit target, [`Tower.CorrectProduct`](TowerEncoding.lean). Both operands and the output must have exactly the chosen level’s width, and the output must represent their product in the quotient. The theorem `correctProduct_iff_eval` reduces the equality to multiplication in every compatible model. Mixed-width operands enter this statement after padding. For the [modulo-17 Rust fixture](../tests/tower.rs), Lean proves that squaring `[0,0,0,1]` gives `[3,3,0,0]` in the quotient.

The mathematical model uses unbounded natural numbers for widths. It leaves byte decoding, machine overflow checks, uniqueness of normal forms and correctness of Rust multiplication open. The Lean specification is independent of the Anneal proof about one Rust helper.

## What the proof connects

At one level of the tower the modulus is $X^k-r(X)$. To reduce the term $c_m X^m$ for $m \ge k$, the code adds $r_i c_m$ to each coefficient at index $m-k+i$. The [general reduction theorem](TowerLaws.lean) shows that this changes the polynomial by a multiple of the modulus. If $i < k$, each destination is strictly below $m$, so the loop can proceed from higher powers to lower ones.

The [Anneal proof](index/Proof.lean) shows that the actual Rust `reduction_index` returns the natural number `m - k + i`, strictly below `m`, under the stated bounds. The selected run verified one of 24 Rust bodies and replayed 3,116 declarations with no proof placeholders. It relies on Anneal’s pinned compiler capture and experimental MIR semantics.

The [request](index/request.json) uses the scalar profile with runtime overflow checks **off**. The workspace release profile enables them. Lean separately proves both intermediate values fit in 64 bits under the same bounds. Verifying the checked build and showing that every call supplies valid inputs remain open.

## Roadmap to a complete proof

The first milestone is a theorem about the entire multiplication routine. The second is an end-to-end claim about the arithmetic opcodes under production build settings. Each box needs evidence that a reviewer can replay.

### 1. Close the multiplication proof

- [ ] **Match the release build.** Replay the [index proof](index/Proof.lean) with Profile v2, overflow checks enabled and the actual target and panic configuration. Show that valid inputs cannot trigger either overflow assertion. Keep the current result labeled separately until then.
- [x] **Specify a whole tower.** [Model the relations](#from-a-descriptor-to-a-tower-element), coefficient order, padding and sparse reduction terms for arbitrary finite depth. Prove the invariants for decoded descriptors.
- [ ] **Prove uniqueness of normal forms.** Show that every quotient element has exactly one coefficient vector of the prescribed width. In particular, equality of two encoded vectors of valid width must imply component-wise equality.
- [ ] **Prove the loops.** Show that convolution accumulates exactly the products with `i + j = m`. Lift the single-step theorem to the entire descending loop by induction. Prove that the result has degree below `k` and is congruent to the product at every tower level.
- [ ] **Discharge the Rust preconditions.** Derive `i < k ≤ m` from the actual loops and descriptors. Prove recursive calls decrease the level, every offset and slice fits, scratch space suffices, and every output coefficient is initialized. Include the scalar and quadratic shortcuts.
- [ ] **Connect MIR to the model.** Replace the open Profile v2 goals with a proof that the captured `mul_into` terminates and writes exactly the specified result. Start with Mod17. Include a negative control where changing one destination index makes verification fail.

### 2. Cover the production opcode

- [ ] **Replace the test backend assumption.** State the required laws for `Base` and prove them for the Montgomery adapter at every supported width, or itemize any remaining trusted library assumptions. Show that the generic code uses only those laws. A proof for Mod17 alone cannot establish this.
- [ ] **Cover the public API.** Connect descriptor parsing, canonical encoding, mixed-level promotion, addition, subtraction and multiplication to [txscript](../../txscript/src/field.rs). Check that malformed inputs return the specified errors without panics on every supported target.
- [ ] **Check resource bounds separately.** Bound allocation, recursion and operation counts for accepted inputs, including sparse and dense descriptors. Compare the bounds with the charged units. Validate the pricing constants with repeatable benchmarks on supported platforms.
- [ ] **Make the evidence reproducible.** Pin compiler and proof toolchains in CI. Run both scripts, the Rust suite and the STWO fixture from a clean checkout. Record the source revision, target, flags, selected bodies and assumptions with each receipt. Fail on unexpected coverage loss, added assumptions or proof placeholders.

## Inspect the open multiplication goals

This optional diagnostic appends the test backend to an unchanged copy of the library. It selects `Tower::<Mod17, u8>::mul_into` and keeps runtime overflow checks enabled. **Expect a nonzero exit** after capture because the generated Profile v2 proof template has open goals.

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/client/src"
cp crypto/field-math/Cargo.toml "$tmp/client/"
cat crypto/field-math/src/lib.rs crypto/field-math/tests/support/mod17.rs > "$tmp/client/src/lib.rs"
cargo anneal init --manifest-path "$tmp/client/Cargo.toml" --profile v2 --proof-dir "$tmp/proof"
cargo anneal verify --manifest-path "$tmp/client/Cargo.toml" --overflow-checks \
  --instantiate '{"path":"Tower::<B, E>::mul_into","args":["Mod17","u8"]}' \
  --proof-dir "$tmp/proof" --artifacts "$tmp/artifacts"
```

Inspect `$tmp/artifacts/capture/Captured.lean` for the five internal bodies covering recursion, coefficient addition, multiplication and zero, and the reduction index. No stubs are used. Whole-crate capture still encounters unsupported generic items and closures in this Anneal release.
