# Aeneas verification of field tower multiplication

[Charon](https://github.com/AeneasVerif/charon) reads the [Rust kernel](../../src/lib.rs) with overflow checks enabled. [Aeneas](https://github.com/AeneasVerif/aeneas) turns `Tower::mul_into` and its dependencies into a Lean module called `FieldTower`. The generated function takes the coefficient operations as a parameter. We can state what multiplication must do once, then prove separately that a concrete backend meets those conditions.

## What Lean checks

[Proofs.lean](Proofs.lean) connects two parts of the generated code to the same mathematical definitions used by the standalone proofs.

- `reduction_index_spec` uses [the mathematical bounds](../TowerLaws.lean). For machine integers with `i < k ≤ m`, the checked subtraction and addition succeed, and the result is exactly `m - k + i < m`.
- `mul_into_base_spec` covers level zero. With nonempty input and output slices, Rust reads the first coefficient of each input and updates the first output coefficient. It preserves the output tail and scratch. This assumes the supplied `Base.mul` succeeds and represents multiplication in a commutative ring.
- `mul_into_base_matches_tower` uses that fact for one-coefficient inputs and output. It proves that the entire represented output equals the result of [`Tower.multiply`](../TowerProduct.lean).

## Quadratic shortcut

[`mul_into_quadratic_matches_tower`](Quadratic.lean) covers the generated kernel at level 1 with degree 2. For arbitrary inputs $a+bX$ and $c+dX$ and the rule $X^2=r_0+r_1 X$, its two output coefficients are

$$
(ac+r_0bd,\; ad+bc+r_1bd).
$$

The proof applies to any commutative ring with decidable equality. It assumes that the supplied base addition and multiplication succeed and represent the corresponding ring operations. Each input and the output have two coefficients. The output can start with any values, and the kernel leaves the scratch buffer unchanged.

The [loop proof](QuadraticLoop.lean) checks the terms after decoding. Their indices and represented coefficients must match [the sparse rule](../TowerSparse.lean) for `[[r₀], [r₁]]`. This covers all four layouts, including the rule $X^2=0$ with no stored terms. The [full branch proof](Quadratic.lean) combines the loop with the initial products and uses [the shortcut identity](../TowerUnique.lean) to equate the entire represented output with `Tower.multiply`.

[The Mod17 corollary](QuadraticWitness.lean) constructs the sparse rule and supplies the arithmetic laws for the [Lean backend over integers modulo 17](Mod17.lean). Its inputs and rule coefficients are universally quantified. The production Montgomery adapter still needs its own proof.

[Two execution tests](Examples.lean) run the generated function with a Lean implementation of arithmetic modulo 17. For the [two-level Rust fixture](../../tests/tower.rs), squaring `[0,0,0,1]` gives `[3,3,0,0]`. For the sparse relation $X^3=1+X^2$, squaring $X^2$ gives `[1,1,1]`. These tests exercise recursive calls and descending reduction on specific inputs. The general recursive case remains open.

The [standalone multiplication theorem](../TowerProduct.lean) covers every valid tower. To connect the remaining Rust branches to it, we must prove that the first of the two returned buffers represents the expected coefficients for any initial scratch contents.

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

1. Prove the generic convolution loop accumulates exactly the products with `i+j=m`. Show that descending sparse reduction preserves the live prefix of the [dense reference calculation](../TowerReduction.lean). Rust leaves the discarded high coefficients in scratch.
2. Prove the scratch and slice bounds, termination and output equality by induction on the tower depth. Each nontrivial level of width `n=k*s` reserves `(2*k-1)*s + s = 2*n` slots. The next call needs at most half the current width. This explains the caller’s `4*n` allocation. The checked machine arithmetic still needs justification.
3. Connect the decoded tower, caller preconditions and production coefficient operations to these hypotheses. The parser, mixed scalar shortcut in `apply`, Montgomery backend and opcode pricing lie outside this extraction.

The proofs rely on Charon’s translation of Rust MIR, Aeneas’s functional translation and its models of Rust library operations. [Anneal](../README.md) checks its own claims separately under its own toolchain.
