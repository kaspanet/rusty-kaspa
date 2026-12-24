# Aeneas verification of the Rust field tower API

[Charon](https://github.com/AeneasVerif/charon) reads the [Rust crate](../../src/lib.rs) for `x86_64-unknown-linux-gnu` with overflow checks enabled. [Aeneas](https://github.com/AeneasVerif/aeneas) translates `Tower::new`, `Tower::apply`, `Tower::operation_counts` and their dependencies into Lean. The combined theorem starts with three arbitrary byte slices and a field operation. It requires termination and gives the result bytes or the specific Rust error.

The proof of [`new_apply_matches`](EndToEnd.lean) assumes only the coefficient backend contracts. Construction supplies the degree bound and all buffer sizes. There is no script-size premise. The native and `ruint` implementations in txscript still need proofs of the coefficient operations.

## What Lean checks

| Stage | Checked property | Review |
| --- | --- | --- |
| Descriptor | Degree cap, byte counts, low-first ordering, sparse coefficients and original indices, first error, reusable buffer sizes | [Specification](DescriptorSpec.lean) and [statements](DescriptorTheorems.lean) |
| Level lookup | Exact prefix for each valid length, cached widths, degrees and saturating product counts, rejection otherwise | [Statements](DescriptorTheorems.lean) |
| Coefficient bytes | Canonical decoding, encoding, both round trips, exact lengths and order | [Specification](CodecSpec.lean) and [statements](CodecTheorems.lean) |
| Arithmetic | Zero extension, addition, subtraction, scalar and mixed-level multiplication in either order, fused accumulation at every depth | [Kernel and public guarantees](PublicTheorems.lean) and [mathematical guarantees](../TowerTheorems.lean) |
| Public byte API | Result at the larger level, exact validation errors, reuse after success or error | [Specification](PublicSpec.lean) and [statements](PublicTheorems.lean) |
| Backend contracts | Proved for Lean modulo 17 and a fixed-modulus Lean Montgomery model | [Arithmetic](BaseSpec.lean), [codec](CodecSpec.lean) and [Montgomery statements](MontgomeryTheorems.lean) |
| Historical Rust library | Five x86-64 `crypto-bigint` functions for carry, borrow and little-endian decoding | [Limb statements](LimbTheorems.lean) |

## Reading the byte theorem

After the [standalone reading guide](../README.md#reading-guide), read `runTower`, `PublicResult` and `ByteResult` in [PublicSpec.lean](PublicSpec.lean), then [PublicTheorems.lean](PublicTheorems.lean). In `f ⦃ P ⦄`, the computation must finish successfully in the Aeneas semantics. Returning a Rust `Result::Err` is a successful computation reporting an error. A panic or divergence does not satisfy the theorem.

On success the operand lengths identify two prefixes. The result uses the larger prefix and exactly the larger byte length. Each input and the output must be a concatenation of the specified canonical coefficient encodings. In every commutative target ring realizing that prefix, the decoded result evaluates to the requested operation on the two original values. [Uniqueness](../TowerUnique.lean) forces the entire coefficient vector. No primality or irreducibility premise is required.

The descriptor starts at the base ring. Each degree byte `k` is followed by `k` full elements of the preceding level, with the constant coefficient first. An empty descriptor is valid. The following order of checks is part of the contract.

1. A cumulative degree above 256 gives `DegreeOverflow`, even if the body is missing. For `k < 2` or insufficient remaining bytes, return `MalformedExtension`. A complete rule containing an invalid coefficient gives `NonCanonicalElement` before later rules are inspected.
2. Check both operand lengths against the available levels. Either mismatch gives `InvalidOperandWidth` even when the other operand has a noncanonical coefficient.
3. Decode the left operand, then the right. An invalid coefficient gives `NonCanonicalElement`. All calls from the constructor and public operation supply complete chunks.

[`new_apply_error`](PublicProof.lean) gives the exact rejection result. [`apply_matches_tower`](PublicProof.lean) also describes the updated Rust tower. On either return path its backend, levels, index, coefficient width and buffer lengths satisfy the same invariants. A failed decode may have changed some buffer contents. The next call needs no assumptions about those contents.

## How the arithmetic proof fits together

- [DescriptorProof](DescriptorProof.lean), [DescriptorSparse](DescriptorSparse.lean) and [TowerLevels](TowerLevels.lean) identify the decoded tower and the lookup result. Each stored coefficient keeps its original index and lower-level width. Omitted coefficients are zero.
- [ApplyChecks](ApplyChecks.lean) verifies validation and decoding. [ApplyArithmetic](ApplyArithmetic.lean) verifies all operation branches, including padding in the reused buffers. [MixedProduct](MixedProduct.lean), [MulBlocks](MulBlocks.lean) and [MulWrapper](MulWrapper.lean) show that multiplication by the smaller element acts separately on each block of the larger one.
- [MulCorrect](MulCorrect.lean) inducts on the selected tower prefix. The generated `add_product` adds the standalone [`Tower.multiply`](../TowerProduct.lean) result to an arbitrary accumulator. Starting from zero gives the product. The kernel theorem accepts any valid depth and degree for which twice the width fits in `usize` and the slices satisfy the stated sizes. The public parser enforces `MAX_DEGREE = 256`, which implies the machine bound.
- [Bounds](MulBounds.lean), [buffers](MulBuffers.lean) and [the general branch](MulGeneric.lean) justify arithmetic, indexing and scratch reuse. At width `n = k * s`, the low powers stay in the output. The high powers use `(k - 1) * s` cleared slots and the recursive child needs `s - 1` more. The sum is `n - 1`. Every call preserves the scratch length.
- [Convolution](MulConvolution.lean) accumulates products at `i + j`. [Descending reduction](MulReduction.lean) adds each retained rule term to `m - k + i < m`. [Convolution evaluation](MulConvolutionMath.lean), [sparse evaluation](MulSparseMath.lean) and [reduction evaluation](MulReductionMath.lean) track the live part of the polynomial. [MulModel](MulModel.lean) uses uniqueness to identify the full accumulated remainder.

## Base case and checked arithmetic

[Proofs.lean](Proofs.lean) connects the generated code to the same mathematical definitions used by the standalone proofs.

- `reduction_index_spec` uses [the mathematical bounds](../TowerLaws.lean). For machine integers with `i < k ≤ m`, the checked subtraction and addition succeed, and the result is exactly `m - k + i < m`.
- `add_mul_default_spec` proves that the generated default computes `sum + a * b` when the supplied multiplication and addition succeed and represent those ring operations.
- `add_product_base_spec` covers level zero. With nonempty input and output slices, Rust adds the product of the first input coefficients to the first output coefficient. It preserves the output tail and scratch. The proof assumes the supplied `Base.add_mul` succeeds and represents `sum + a * b` in a commutative ring.
- `add_product_base_matches_tower` uses that fact for one-coefficient inputs and output. The entire represented output equals the initial output plus the product given by [the tower specification](../TowerProduct.lean).

## Quadratic shortcut

[`add_product_quadratic_matches_tower`](Quadratic.lean) covers the generated kernel at level 1 with degree 2. For inputs $a+bX$ and $c+dX$, an initial output $u+vX$, and the rule $X^2=r_0+r_1 X$, the two final coefficients are

$$
(u+ac+r_0bd,\; v+ad+bc+r_1bd).
$$

The proof applies to any commutative ring with decidable equality. It assumes the supplied multiplication and `add_mul` succeed and implement their ring laws. The inputs and output each have two coefficients. The scratch buffer is unchanged, and any higher descriptor levels are irrelevant at this depth.

The [loop proof](QuadraticLoop.lean) uses the checked reduction index to update each retained coefficient at its original position. The decoded indices and coefficients must match [the sparse rule](../TowerSparse.lean) for `[[r₀], [r₁]]`. This covers all four layouts, including the rule $X^2=0$ with no stored terms. The [full branch proof](Quadratic.lean) combines these updates with the initial products and uses [the shortcut identity](../TowerUnique.lean) to equate the represented output with the mathematical accumulator plus `Tower.multiply`.

[The Mod17 corollary](QuadraticWitness.lean) constructs the sparse rule and supplies the arithmetic laws for the [Lean backend over integers modulo 17](Mod17.lean). The inputs, rule coefficients and initial accumulator are universally quantified. The production native and `ruint` implementations still need their own proofs.

[Two execution checks](Examples.lean) run the generated function with the Mod17 backend and nonzero initial output and scratch. For the [two-level Rust fixture](../../tests/tower.rs), adding the square of `[0,0,0,1]` to `[2,4,6,8]` gives `[5,7,6,8]`. For the sparse relation $X^3=1+X^2$, adding the square of $X^2$ to `[16,5,7]` gives `[0,6,8]`. These checks exercise recursive calls and descending reduction on specific inputs.

## Backend boundary

[ArithmeticLaws](BaseSpec.lean) require a representation in a commutative ring with decidable equality. Zero, addition, subtraction, multiplication and fused multiply-add must succeed with their ring meanings. Cloning preserves meaning and `ne` reflects inequality. [CodecLaws](CodecSpec.lean) require a fixed positive width, canonical decoding on full chunks and appending the canonical encoding when the new length fits. These laws concern individual coefficient calls.

- [Modulo 17](Mod17.lean) supplies a Lean implementation. [BaseWitness](BaseWitness.lean) and [CodecWitness](CodecWitness.lean) prove the contracts. The resulting `mod17_new_apply` has no backend or size premises.
- [MontgomerySpec](MontgomerySpec.lean) models a positive modulus fitting the limb array, a positive coprime radix and a low-limb cancellation parameter. [MontgomeryTheorems](MontgomeryTheorems.lean) covers existence of that parameter for odd moduli and power-of-two radices, reduction and its range, storage, retrieval, addition, subtraction, multiplication and canonical little-endian bytes. [MontgomeryBackend](MontgomeryBackend.lean) uses reduced words at one fixed modulus. [MontgomeryPublic](MontgomeryPublic.lean) proves the byte API for this model when the positive byte width can represent the residue range. Both backend contracts are discharged.
- [LimbTheorems](LimbTheorems.lean) concerns actual functions from the historical `crypto-bigint` library. The multiplication helpers return the two halves of a complete product plus two addends. Addition returns its low word and carry. Subtraction returns the wrapped low word and borrow mask. These results quantify over every input word. For every exact-width slice of `8 * n` bytes, the generated `Uint::from_le_slice` returns the correct little-endian integer and each limb equals the value of its eight-byte chunk. [The padded input theorem](MontgomeryTheorems.lean) composes that reader with a mathematical range check and conversion into Montgomery form. It assumes the buffer contains the input followed by zeros.

The [current txscript backends](../../../txscript/src/field/coefficients.rs) use ordinary residues in native integers and `ruint`. A production refinement must restrict coefficients to canonical values at a common modulus. For example, the native addition relies on the second operand being below the modulus, while the generic laws quantify over every member of the coefficient type. A proof must show that zero and decoding establish this invariant, that all arithmetic and cloning preserve it, and that byte conversion agrees with the canonical little-endian codec. The historical Montgomery proofs are independent of those implementations.

[`operation_counts_matches_prefix`](DescriptorTheorems.lean) verifies the public `operation_counts` wrapper. It returns the selected degree and the scheduled base multiplication count before any mixed-width shortcut. Addition and subtraction report zero products. An unknown width gives `InvalidOperandWidth`. Modulus validation and dispatch, mapping errors to script errors and opcode pricing remain outside the proof. Actual allocation and stack limits are outside the Aeneas memory model.

## Why the Rust code uses explicit loops

The pinned translator can follow slice operations and explicit loops through the parser, sparse term selection and mixed-level arithmetic. The corresponding iterator chains and closures introduce unsupported dependencies. The helpers keep the generated loop bodies separate, including the generic recursive branch of `add_product`. The constructor uses checked multiplication with a maximum fallback because translating `saturating_mul` directly produces unresolved axioms. It propagates a descriptor decoding error explicitly because using `?` there fixes the generated tower result to a single Lean universe.

## Reproduce

From the repository root on x86-64 Linux, run

```sh
crypto/field-tower/verification/aeneas/setup.sh
crypto/field-tower/verification/aeneas/verify.sh
```

The [setup script](setup.sh) installs the [Aeneas release](https://github.com/AeneasVerif/aeneas/releases/tag/nightly-2026.12.23-6aaefc2), its bundled Charon, Rust nightly 2026-11-25 and Lean 4.36.0 in a versioned cache. It checks the release archives against SHA-256 digests and uses the backend's pinned Lean dependencies. The tested cache occupied about 7.5 GiB. Allow extra space for temporary files. You need Bash, Rustup, Git, curl, Python 3, a C toolchain, GNU coreutils, tar, zstd and flock. The first run needs network access.

To choose a cache location, export `AENEAS_HOME` before running either command. The default is `$XDG_CACHE_HOME/kaspa-field-tower/aeneas-6aaefc2`, with `$HOME/.cache` as the fallback cache root. Aeneas uses a private `RUSTUP_HOME`. The [Anneal runner](../verify.sh) keeps its existing Lean 4.35.0 requirement.

The [verification script](verify.sh) extracts the current source on each run and checks the model and proofs in a temporary directory. To inspect the generated Lean and Charon files, give [extract.sh](extract.sh) a **new** output directory.

```sh
out=$(mktemp -d)/model
crypto/field-tower/verification/aeneas/extract.sh "$out"
less "$out/FieldTower.lean"
```

The output includes the source hash and tool versions in `provenance.txt`, the intermediate representation in `field_tower.llbc`, and extraction logs. These are build products. The proof sources and setup scripts live in Git.

Setup also caches the published `crypto-bigint 0.5.2` and `subtle 2.6.1` source archives. [extract-limbs.sh](extract-limbs.sh) checks their SHA-256 digests against [historical-limbs.sha256](historical-limbs.sha256) before translating the selected functions with default features disabled. To inspect these sources and generated bodies, run

```sh
limbs=$(mktemp -d)/limbs
crypto/field-tower/verification/aeneas/extract-limbs.sh "$limbs"
less "$limbs/Muladd.lean"
```

The pinned release uses `-loops-to-rec` for mutual recursion between the convolution loop and the multiplication kernel. The runner checks the unchanged translations and handwritten proofs with warnings treated as errors. It checks generated body and theorem ownership, rejects local axioms and proof placeholders, and audits the dependencies of the listed entry points against `propext`, `Classical.choice` and `Quot.sound`. [Examples](Examples.lean) execute the extracted functions on recursive and sparse products, mixed operands and invalid inputs. Trust includes Lean’s kernel, the Rust MIR capture, Aeneas translation and its Rust library models. [Anneal](../README.md) runs independently.

## Historical Montgomery diagnostics

The following optional commands isolate the remaining translation failures in the old library. Each expects a new output directory and exits unsuccessfully with the pinned translator. Inspect the generated `charon.log` and `aeneas.log`.

```sh
crypto/field-tower/verification/aeneas/probe-montgomery.sh "$(mktemp -d)/reduce" reduction
crypto/field-tower/verification/aeneas/probe-montgomery.sh "$(mktemp -d)/encode" encoding
```

For `montgomery_reduction`, the translator reports an unimplemented case in the inner loop at `src/uint/modular/reduction.rs` lines 32–36. For `Uint::write_le_bytes`, it reports an internal error at `core::iter::Iterator`. These diagnostic attempts are separate from the passing verification suite.
