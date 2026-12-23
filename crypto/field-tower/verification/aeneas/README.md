# Aeneas verification of field tower accumulation

[Charon](https://github.com/AeneasVerif/charon) reads the [Rust kernel](../../src/lib.rs) with overflow checks enabled. [Aeneas](https://github.com/AeneasVerif/aeneas) turns `Tower::add_product` and its dependencies into a Lean module called `FieldTower`. The generated function takes the coefficient operations as a parameter. It accumulates the product of its inputs into the supplied output.

## What Lean checks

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

[Two execution checks](Examples.lean) run the generated function with the Mod17 backend and nonzero initial output and scratch. For the [two-level Rust fixture](../../tests/tower.rs), adding the square of `[0,0,0,1]` to `[2,4,6,8]` gives `[5,7,6,8]`. For the sparse relation $X^3=1+X^2$, adding the square of $X^2$ to `[16,5,7]` gives `[0,6,8]`. These checks exercise recursive calls and descending reduction on specific inputs. The general recursive case remains open.

The [standalone multiplication theorem](../TowerProduct.lean) covers every valid tower. The remaining Rust branches need an equivalence proof for arbitrary initial output and scratch.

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

The pinned release uses `-loops-to-rec`. With the default loop translation, Lean cannot establish monotonicity of a recursive call inside the convolution loop. Recursive loop translation lets Lean accept the generated recursive definitions unchanged. Termination for the remaining branches still needs a proof.

## Remaining work

1. Prove the generic convolution loop accumulates exactly the products with `i+j=m`. Show that descending sparse reduction preserves the live prefix of the [dense reference calculation](../TowerReduction.lean). Rust accumulates low powers directly in the output and clears the high-power scratch segment before computing the unreduced coefficients.
2. Prove the scratch and slice bounds, termination and output equality by induction on the tower depth. A recursive level of width `n=k*s` reserves `(k-1)*s` slots for its high powers, and its child of width `s` needs at most `s-1` slots by the same argument. The planned bound is `n-1` slots, which is the caller's allocation. The checked machine arithmetic still needs justification.
3. Connect the decoded tower, caller preconditions and production coefficient operations to these hypotheses. The parser, mixed-width shortcut in `apply`, native and `ruint` backends and opcode pricing lie outside this extraction.

The proofs rely on Charon’s translation of Rust MIR, Aeneas’s functional translation and its models of Rust library operations. [Anneal](../README.md) checks its own claims separately under its own toolchain.
