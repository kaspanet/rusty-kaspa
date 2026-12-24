# Aeneas verification of the Rust field tower API

The [production API](../../src/residues.rs) accepts minimally encoded little-endian moduli from 2 through $2^{4096}-1$, including even and composite values. Each coefficient occupies the full byte width of the modulus. The [generic API](../../src/lib.rs) supports any backend that meets the coefficient contracts.

## What Lean checks

| Stage | Checked behavior | Review |
| --- | --- | --- |
| Modulus and dispatch | Reject invalid moduli before parsing the descriptor and select the smallest fitting backend | [Modulus](Modulus.lean), [production statements](ResidueTheorems.lean) |
| Descriptor | Check degrees, the cumulative cap of 256 and byte lengths. Preserve coefficient order and the original indices of nonzero terms | [Descriptor statements](DescriptorTheorems.lean) |
| Operands | Check both widths before decoding either operand. Reject noncanonical coefficients | [Operand specification](ApplySpec.lean) |
| Arithmetic | Add, subtract and multiply at equal or mixed levels, including scalar, quadratic and recursive branches. Check termination, indexing and buffer bounds | [Generic statements](PublicTheorems.lean) |
| Encoding | Return the exact canonical bytes at the larger operand width. Preserve both round trips for full-width coefficients | [Codec statements](CodecTheorems.lean) |
| Reuse and counts | Preserve a usable tower after success or error. Return the degree and scheduled product count for a valid width or `InvalidOperandWidth` | [Production statements](ResidueTheorems.lean) |

## Reading guide

1. Review the [standalone tower specification and statements](../README.md#reading-guide).
2. Read [BaseSpec.lean](BaseSpec.lean) and [CodecSpec.lean](CodecSpec.lean) for the generic backend contracts. [DescriptorSpec.lean](DescriptorSpec.lean) and [ApplySpec.lean](ApplySpec.lean) define input validation.
3. Read [PublicSpec.lean](PublicSpec.lean) and [PublicTheorems.lean](PublicTheorems.lean) for the generic API.
4. Read [ResidueSpec.lean](ResidueSpec.lean) and [ResidueTheorems.lean](ResidueTheorems.lean) for the production API and all seven backend sizes.

## External ruint contracts

The native `u64` backend covers moduli of 1 to 8 bytes without calling `ruint`. For 9 to 512 bytes, the extracted [Rust adapter](../../src/coefficients.rs) uses 128-, 256-, 512-, 1024-, 2048- or 4096-bit integers. The wide results assume that `ruint` implements the following [type](FieldTower/TypesExternal.lean) and [operation](FieldTower/FunsExternal.lean) contracts.

| Operation | Assumed behavior |
| --- | --- |
| Byte conversion | Read the unsigned little-endian value and expose its fixed-width little-endian bytes |
| Addition and subtraction | Wrap at the integer width and report the correct carry or borrow when requested |
| `mul_mod` | Return the product reduced modulo the supplied modulus |
| Comparison, cloning and constants | Compare unsigned values, preserve copies and return the correct zero and bit capacity |

## Scope

Verification ends at `ResidueTower`. [Txscript](../../../txscript/src/field.rs) handles script error mapping, [pricing](../pricing.md) and metering separately. The results rely on Lean, Charon, Aeneas and their runtime models. Physical memory and stack availability are outside those models.

## Reproduce

Run from the repository root on x86-64 Linux.

```sh
crypto/field-tower/verification/aeneas/setup.sh
crypto/field-tower/verification/aeneas/verify.sh
```

Setup installs the pinned Aeneas release and bundled Charon, Rust nightly 2026-11-25 and Lean 4.36.0. It prepares the backend’s pinned Lean dependencies and checks source archive digests. You need Bash, Rustup, Git, curl, Python 3, a C toolchain, GNU coreutils, tar, zstd and flock. The first setup needs network access. The cache takes roughly 7.5 GiB, with additional space used by extraction and replay. [Setup script](setup.sh), [pinned Aeneas release](https://github.com/AeneasVerif/aeneas/releases/tag/nightly-2026.12.23-6aaefc2)

Set `AENEAS_HOME` before both commands to use a different cache. The default is `$XDG_CACHE_HOME/kaspa-field-tower/aeneas-6aaefc2`, with `$HOME/.cache` as the fallback cache root. The tools use a private `RUSTUP_HOME`. The independent Anneal runner uses Lean 4.35.0. [Anneal reproduction](../README.md#reproduce-the-results)

Extraction checks the `ruint` 1.20.0 and `ruint-macro` 1.2.1 archive digests against the workspace lockfile pins. It recompiles these artifacts with defaults disabled and `alloc` enabled for `ruint`. Charon reads the current field-tower source with `residues`, overflow checks and target `x86_64-unknown-linux-gnu`. It keeps the external `ruint` bodies opaque. Aeneas emits the Lean types and methods with `-loops-to-rec -all-computable -split-files`. The script supplies the reviewed external model files for the signatures used in the translation. [Archive pins and checks](ruint-archives.sh), [extraction script](extract.sh)

Give extraction a new directory to inspect its generated outputs.

```sh
out=$(mktemp -d)/model
crypto/field-tower/verification/aeneas/extract.sh "$out"
less "$out/FieldTower/Funs.lean"
```

`FieldTower/Types.lean` and `FieldTower/Funs.lean` are generated. The external modules next to them are the checked-in models copied by the script. `provenance.txt` records the source and archive hashes, target, features and tool versions. `field_tower.llbc` is the captured intermediate representation, and the extraction directory contains the build and translation logs. [Extraction script](extract.sh), [external type model](FieldTower/TypesExternal.lean), [external function models](FieldTower/FunsExternal.lean)

The replay compiles the generated sources and handwritten proofs with warnings treated as errors and executes the checked examples. Its audit checks ownership of generated bodies and theorem declarations, rejects local axioms and proof placeholders, and allows only `propext`, `Classical.choice` and `Quot.sound` in the listed theorem dependencies. The result relies on Lean’s kernel, Charon’s MIR capture, Aeneas translation and library models, including the explicit external boundary above. [Replay script](verify.sh), [execution checks](Examples.lean)
