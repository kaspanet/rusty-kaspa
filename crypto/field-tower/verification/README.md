# Field tower arithmetic in Lean and Rust

Lean checks the extracted Rust tower API from descriptor and operand bytes to canonical result bytes or a specified error, given the coefficient backend laws. The same mathematical tower specification supports an independent Anneal check of the reduction index. [Rust kernel](../src/lib.rs), [Aeneas verification](aeneas/README.md), [Anneal](https://github.com/google/anneal/blob/anneal-v0.2.0-alpha.19/docs/alpha.md)

| Stage | Coverage | Review |
| --- | --- | --- |
| Standalone Lean tower | Descriptor and coefficient ordering, sparse storage, unique normal forms, promotion and arithmetic at arbitrary valid depths | [Tower specification](TowerSpec.lean), [theorems](TowerTheorems.lean) |
| Rust bytes to coefficients | Descriptor parsing and degree-cap errors, sparse storage, cached widths and exact prefix lookup, canonical full-chunk decoding and validation order | [Descriptor theorems](aeneas/DescriptorTheorems.lean), [codec theorems](aeneas/CodecTheorems.lean) |
| Rust coefficient arithmetic | Addition, subtraction, promotion, base scalar multiplication, mixed-level block multiplication, the first quadratic shortcut and recursive multiply-accumulate. Scratch capacity, machine arithmetic, indices and termination are proved for every accepted tower | [Public theorems](aeneas/PublicTheorems.lean), [kernel theorem](aeneas/MulCorrect.lean) |
| Rust coefficients to bytes | Low-first encoding, exact result widths and both round trips on full chunks | [Codec theorems](aeneas/CodecTheorems.lean) |
| Rust byte API | Construction and application on arbitrary byte slices under the backend laws, with exact errors and reusable tower state after either outcome | [Public specification](aeneas/PublicSpec.lean), [public theorems](aeneas/PublicTheorems.lean) |
| Backends | Both laws are discharged for the Lean Mod17 backend and the historical Montgomery integer model. Separate proofs cover five extracted historical `crypto-bigint` routines. Refinement of the current native and `ruint` adapters remains open | [Mod17 arithmetic](aeneas/BaseWitness.lean), [Mod17 codec](aeneas/CodecWitness.lean), [historical Montgomery](aeneas/MontgomeryTheorems.lean), [historical limb routines](aeneas/LimbTheorems.lean), [current adapters](../../txscript/src/field/coefficients.rs) |
| Anneal | The scalar reduction index proof checks the capture with runtime overflow checks off. The Profile v2 multiply-accumulate capture has open proof obligations | [Reduction index specification](index/Spec.lean), [open goals](#inspect-the-open-anneal-multiplication-goals) |
| Rust differential comparison | All 24,163,783 tested products matched the original iterator-based kernel using the same test backend | [Comparison](compare.rs) |

## Reading guide

1. Read the tower definitions and mathematical guarantees. For the decoded descriptor `[(2, [2,0])]` over $\mathbb{F}_5$, the rule is $X^2=2$ and `[a,b]` means $a+bX$. The exact square of `[0,1]` is `[2,0]`. Verify the length requirement and the quantification over compatible target rings. Here the base ring has no root of $X^2=2$, so compatible target rings must include extensions. [TowerSpec.lean](TowerSpec.lean), [TowerTheorems.lean](TowerTheorems.lean)
2. Read the backend contracts and byte validation rules. The contracts specify the coefficient representation, arithmetic including `add_mul`, comparison, cloning, fixed byte width and unique canonical encoding. Descriptor entries proceed from the lowest extension outwards. Both operand widths are checked before decoding either operand. With a single-byte codec modulo 5, the descriptor above is `[2,2,0]`. [BaseSpec.lean](aeneas/BaseSpec.lean), [CodecSpec.lean](aeneas/CodecSpec.lean), [DescriptorSpec.lean](aeneas/DescriptorSpec.lean), [ApplySpec.lean](aeneas/ApplySpec.lean)
3. Read the byte API postconditions and the statements that use them. `new_apply_matches` covers construction followed by application for arbitrary byte slices. `new_apply_error` isolates exact rejection and its precedence. `apply_matches_tower` proves the byte result and `Reusable`, which is equality of the backend, coefficient width, level data and index, together with preservation of working-buffer lengths. `mod17_new_apply` supplies the backend laws using the Lean Mod17 backend. The successful result represents the indicated operation in every compatible target ring and occupies the larger operand’s byte width. [PublicSpec.lean](aeneas/PublicSpec.lean), [PublicTheorems.lean](aeneas/PublicTheorems.lean)

The review files state the claims and name their proofs after `:=`. The loop invariants are in separate proof files. Aeneas notation `f ⦃ P ⦄` requires termination with a value satisfying `P`. Rust `Err` is such a value, while a panic or divergence fails the claim. For focused statements, see the descriptor, codec and historical backend guides. [Descriptor theorems](aeneas/DescriptorTheorems.lean), [codec theorems](aeneas/CodecTheorems.lean), [historical Montgomery definitions](aeneas/MontgomerySpec.lean), [historical Montgomery theorems](aeneas/MontgomeryTheorems.lean), [historical model with the byte API](aeneas/MontgomeryPublic.lean), [historical limb theorems](aeneas/LimbTheorems.lean)

## How the optimized kernel works

The [crate](../Cargo.toml) uses `core` and `alloc` and has no Cargo dependencies. Txscript supplies the [coefficient implementations](../../txscript/src/field/coefficients.rs). The same Rust source is compiled for normal use and extracted for verification.

The Rust port adapts Ori Newman’s implementation. The opcode accepts minimally encoded little-endian moduli from 2 through $2^{4096}-1$, including even and composite values. Each base coefficient occupies the full byte width of the modulus, so it occupies one byte even for $p=2$. The pricing guide compares the charges based on the selected backend’s capacity in 64-bit limbs with measured execution times. [Rust port](../src/lib.rs), [Ori Newman’s implementation](https://github.com/someone235/rusty-kaspa/tree/a18a81d4ea86331b7e060428c1a4cd94c16a2fff/crypto/txscript/src), [pricing measurements](pricing.md), [70-query STWO benchmarks](benchmarks.md)

`Tower::apply` reuses coefficient and scratch buffers. For a mixed-width product it uses the narrower element to scale successive blocks of the wider element. For example, CM31 × QM31 takes two CM31 products. When the narrower element is one base coefficient, the scalar branch uses direct coefficient multiplication. `Tower::add_product` adds a same-width product into the current output. General multiplication first zeroes the output, so recursive calls can accumulate directly into their destination. The theorem `add_product_matches_tower` also covers an arbitrary initial accumulator. [Rust kernel](../src/lib.rs), [mixed product proof](aeneas/MixedProduct.lean), [kernel theorem](aeneas/MulCorrect.lean)

At a level of width `n = k*s`, high powers use `n-s` slots and the recursive call uses `s-1`. The reusable scratch buffer has `n-1` coefficients at the largest level. The parser caps the total degree at 256, and the composed proof derives the checked arithmetic bounds and scratch capacity from these invariants. The recursion receives depth explicitly and reuses the same descriptor slice. Verification extracts this Rust implementation directly. [Buffer and index specification](aeneas/DescriptorSpec.lean), [machine bounds](aeneas/MulBounds.lean)

## Reproduce the results

Run the standalone mathematics with Lean 4.36.0 from the repository root.

```sh
(cd crypto/field-tower/verification && lake build)
```

Run the pinned Aeneas replay on x86-64 Linux. It extracts the Rust kernel and selected historical library routines, compiles the Lean proofs and audits the theorem dependencies. [Setup and replay instructions](aeneas/README.md#reproduce)

```sh
crypto/field-tower/verification/aeneas/setup.sh
crypto/field-tower/verification/aeneas/verify.sh
```

The separate Anneal runner uses Lean 4.35.0 and cargo-anneal 0.2.0-alpha.19. Set `LEAN` to the Lean 4.35.0 executable when it is outside `PATH`. The `--lean-only` option checks the standalone mathematics with that toolchain. [Anneal scalar request](index/request.json)

```sh
cargo install --locked cargo-anneal@0.2.0-alpha.19
cargo anneal setup
crypto/field-tower/verification/verify.sh
```

Run the Rust tests and differential comparison from the repository root. The comparison needs the original extraction commit in the local Git history. It builds the original iterator-based kernel and compares all $17^6 = 24{,}137{,}569$ ordered quadratic cases over $\mathbb{F}_{17}$ and another 26,214 deterministic cubic, mixed-level and recursive cases through degree 12. The workspace suites include field and hash chain scripts, Groth16 and the STWO fixture. [Comparison script](compare.sh), [original extraction commit](https://github.com/michaelsutton/rusty-kaspa/commit/59f4be37e237abba2cb4adf9c627c1003b469d96)

```sh
crypto/field-tower/verification/compare.sh
cargo test --locked --release -p kaspa-field-tower -p kaspa-txscript --lib --tests
```

## From a descriptor to a tower element

A degree-$k$ rule contributes $k$ consecutive blocks. Each block has the width of the preceding level and represents one coefficient of $r(X)$, starting with the constant term. The layer imposes $X^k = r(X)$. The construction works over commutative rings and supports reducible relations. [Byte descriptor specification](aeneas/DescriptorSpec.lean), [standalone specification](TowerSpec.lean)

For example, the QM31 fixture uses $p = 2^{31}-1$. [Rust fixture](../../txscript/src/field.rs), [Lean fixture](TowerExamples.lean)

| Level | Decoded rule | Relation | Width in base coefficients |
| --- | --- | --- | --- |
| Base | — | Arithmetic modulo $p$ | 1 |
| First | `[p-1, 0]` | $i^2 = -1$ | 2 |
| Second | `[2, 1, 0, 0]` | $u^2 = 2+i$ | 4 |

At the top level, `[a,b,c,d]` denotes $(a+bi)+(c+di)u$. Promoting `[a,b]` to `[a,b,0,0]` preserves its value. [TowerModel.lean](TowerModel.lean)

- Each layer has degree 2 through 255 and the total width grows at least as $2^{\mathrm{depth}}$. Valid prefix widths are distinct. Rust additionally caps the product of the degrees at 256, so at most eight quadratic levels fit. The standalone model also covers larger towers. [TowerShape.lean](TowerShape.lean), [descriptor theorems](aeneas/DescriptorTheorems.lean)
- Flat low-first coefficients round-trip through equal-width blocks. Sparse storage retains the indices of nonzero blocks in increasing order and recovers omitted zero blocks. [TowerBlocks.lean](TowerBlocks.lean), [TowerDescriptor.lean](TowerDescriptor.lean), [TowerSparse.lean](TowerSparse.lean)
- The quotient identifies expressions that agree in every compatible target ring. For a second fixture, with arithmetic modulo 9 and relations $x^2=0$ and $y^2=1+x$, the assignment $x=3$, $y=2$ makes `[1,2,3,4]` evaluate to 1. The reversed list evaluates to 5. [TowerQuotient.lean](TowerQuotient.lean), [TowerEncoding.lean](TowerEncoding.lean), [TowerExamples.lean](TowerExamples.lean)

## Why multiplication works

`Tower.multiply_correct` proves that the recursive standalone algorithm returns a full-width vector for the product in the quotient. The extracted implementation accumulates the same mathematical operations in flat slices. [TowerProduct.lean](TowerProduct.lean), [product specification](TowerEncoding.lean), [Rust kernel theorem](aeneas/MulCorrect.lean)

1. **Convolution.** Coefficient $m$ collects exactly the products with $i+j=m$. The unreduced polynomial has $2k-1$ slots, of which the first $k$ fit directly in the Rust output. [TowerConvolution.lean](TowerConvolution.lean), [Rust convolution proof](aeneas/MulConvolution.lean)
2. **Descending reduction.** The relation $X^k=r(X)$ moves $c_mX^m$ to $c_mX^{m-k}r(X)$. Each destination is below $m$. The standalone proof gives $AB=D+Q(X^k-r(X))$, where $D$ is the remainder. The sparse Rust loop preserves the evaluation of the live prefix at each step. [TowerReduction.lean](TowerReduction.lean), [Rust reduction proof](aeneas/MulReduction.lean), [reduction evaluation](aeneas/MulReductionMath.lean)
3. **Recursion.** Each coefficient is itself a lower-level element. The induction hypothesis justifies its multiply-accumulate, and the first quadratic level has its own direct proof. [TowerProduct.lean](TowerProduct.lean), [quadratic refinement](aeneas/Quadratic.lean), [recursive refinement](aeneas/MulCorrect.lean)

## Why normal forms are unique

Every quotient element has a representative of the stated width. A monic relation $X^k=r(X)$ gives a space of sequences satisfying $u_{n+k}=\sum_{i<k}r_i u_{n+i}$ in which the first $k$ values can be chosen freely. The shift operator satisfies the same relation. Applying a polynomial in this shift to a sequence with a single 1 among its initial values selects a coefficient. The resulting separating extension at each layer proves that agreement in all compatible models gives equality of the full coefficient lists, including over rings with zero divisors. [TowerNormalForm.lean](TowerNormalForm.lean), [TowerRecurrence.lean](TowerRecurrence.lean), [TowerOperators.lean](TowerOperators.lean), [TowerExtension.lean](TowerExtension.lean), [TowerUnique.lean](TowerUnique.lean), [additional statements](TowerAdditionalTheorems.lean)

## Roadmap to a complete proof

- **Production coefficients.** Prove the current native `u64` and `ruint` adapters satisfy the arithmetic and codec contracts on values reachable at a fixed modulus. Include modular operations, the native fused multiply-add, the larger integer library operations, canonical decoding and encoding. The historical Montgomery model and selected `crypto-bigint` proofs are retained as separate results. [Current adapters](../../txscript/src/field/coefficients.rs), [arithmetic contract](aeneas/BaseSpec.lean), [codec contract](aeneas/CodecSpec.lean), [historical results](aeneas/MontgomeryTheorems.lean)
- **Opcode integration and costs.** Connect modulus validation, dispatch and error mapping in txscript to the generic API theorem. Aeneas models slices, vectors and machine arithmetic through its pinned translation. Allocator and stack availability, pricing, and whole-VM resource accounting have separate proof obligations. The extracted `operation_counts` method returns the degree and the scheduled product count given by the verified descriptor index. This count is taken before mixed-width shortcuts. [Txscript wrapper](../../txscript/src/field.rs), [descriptor specification](aeneas/DescriptorSpec.lean), [pricing](pricing.md)
- **Independent Anneal replay.** The scalar request proves that `reduction_index` returns `m - k + i < m` for `i < k ≤ m` with runtime overflow checks off. Aeneas checks the generated helper and its callers with overflow checks enabled. The scalar Anneal run selects one callable body and replays 3,116 declarations under Anneal’s experimental MIR semantics. Profile v2 still needs a replay of the index proof with the release overflow and panic settings, and a proof for the full accumulating kernel. A useful negative control is to change a destination index in a temporary copy and check that the proof fails. [Anneal request](index/request.json), [Anneal specification](index/Spec.lean), [Anneal proof](index/Proof.lean), [Aeneas proof](aeneas/Proofs.lean)
- **Reproducible checks in CI.** Run both verification scripts, the Rust suite and the STWO fixture from a clean checkout with pinned tools. Record the source revision, target, flags, selected bodies and assumptions. Check for any unexpected changes in proof coverage.

## Inspect the open Anneal multiplication goals

This optional diagnostic appends the Mod17 test backend to a temporary copy of the library. It selects `Tower::<Mod17, u8>::add_product` with runtime overflow checks enabled. The generated Profile v2 proof template has open goals, so the command is expected to exit nonzero after capture.

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/client/src"
cat >"$tmp/client/Cargo.toml" <<'TOML'
[package]
name = "kaspa-field-tower"
version = "0.0.0"
edition = "2024"
TOML
cat crypto/field-tower/src/lib.rs crypto/field-tower/tests/support/mod17.rs >"$tmp/client/src/lib.rs"
cargo anneal init --manifest-path "$tmp/client/Cargo.toml" --profile v2 --proof-dir "$tmp/proof"
cargo anneal verify --manifest-path "$tmp/client/Cargo.toml" --overflow-checks \
  --instantiate '{"path":"Tower::<B, E>::add_product","args":["Mod17","u8"]}' \
  --proof-dir "$tmp/proof" --artifacts "$tmp/artifacts"
```

Inspect the selected function paths in `capture/capture.json` and the captured bodies in `capture/Captured.lean` under `$tmp/artifacts`. This diagnostic uses the default `Base::add_mul` with Mod17. [Test backend](../tests/support/mod17.rs), [Rust kernel](../src/lib.rs)
