# Field tower performance on the 70-query STWO proof

This report records the port before the opcode rules changed. See the [backend pricing measurements](pricing.md) for the current rules and the comparison with Ori’s charges.

The standalone Rust port took **37.9% less time for the single script** and **37.3% less for the 17-transaction replay** than the previous optimized Rust baseline. The port combines [Ori Newman’s multiply-accumulate approach](https://github.com/someone235/rusty-kaspa/blob/a18a81d4ea86331b7e060428c1a4cd94c16a2fff/crypto/txscript/src/field.rs#L220-L262) with the [standalone tower kernel](../src/lib.rs). Recursive calls accumulate `out += x * y` directly into the destination. Only high powers need scratch storage during reduction.

| Workload | Previous Rust | FLINT | Ori’s Rust | Port | vs. previous | vs. Ori |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Single script | 28.51 ms | 21.84 ms | 20.06 ms | 17.72 ms | −37.9% | −11.7% |
| 17 transactions | 29.81 ms | 22.72 ms | 20.83 ms | 18.69 ms | −37.3% | −10.3% |

The single script uses an unlimited test budget. It consumes 507,303,849 script units for 766,455 script bytes and 880,848 payload bytes. It measures VM execution only. The 17-transaction test times sequential acceptance in the test ledger through the join, including mass checks and UTXO updates. All builds reported 15 definitions, 1,655,687 estimated bytes and 6,058,157 compute mass for that replay. These are local execution times. They exclude proving, transaction construction, propagation and block inclusion.

**Output allocation.** In a separate five-trial check, switching only Ori’s result encoding from `vec![0; len]` to [reserving capacity and appending coefficients](../src/lib.rs#L202-L206) brought the single script from 19.81 to 17.55 ms, close to the port’s 17.66 ms. Disabling glibc’s thread cache narrowed the same gap to 0.33 ms in three trials, so the gain may vary by allocator.

## Field operations

The port recorded lower medians than previous Rust in **41 of 41** cases. Compared with Ori, the port was faster in **33 of 33** arithmetic cases and **1 of 8** definitions. Arithmetic includes operand decoding and result encoding. Definition includes setup and teardown. All 33 arithmetic batch hashes matched across the four builds.

Setup is a separate tradeoff. Ori stores small buffers inline with `SmallVec`. The port keeps dependency-free `Vec` buffers, a single scratch allocation and a precomputed level index. The single-script verifier defines the field once, then reuses its buffers.

All times below are nanoseconds per call. Percentages show the change in latency, so negative means faster. Small differences can be noise.

| Field | Operation | Previous Rust | FLINT | Ori’s Rust | Port | vs. previous | vs. Ori |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| M31 | define | 231.0 | 62.6 | 37.2 | 84.5 | −63.4% | +127.2% |
| M31 | add | 77.8 | 41.1 | 33.8 | 16.8 | −78.4% | −50.3% |
| M31 | sub | 77.8 | 43.4 | 33.8 | 16.8 | −78.4% | −50.3% |
| M31 | mul | 89.8 | 44.2 | 34.4 | 17.0 | −81.1% | −50.6% |
| CM31 | define | 297.7 | 97.3 | 71.9 | 151.8 | −49.0% | +111.1% |
| CM31 | add | 108.2 | 49.8 | 35.1 | 20.9 | −80.7% | −40.5% |
| CM31 | sub | 108.2 | 53.5 | 35.5 | 20.6 | −81.0% | −42.0% |
| CM31 | mul | 117.7 | 60.1 | 43.1 | 25.4 | −78.4% | −41.1% |
| QM31 | define | 384.0 | 133.9 | 104.6 | 192.3 | −49.9% | +83.8% |
| QM31 | add | 178.5 | 68.7 | 38.6 | 20.1 | −88.7% | −47.9% |
| QM31 | sub | 178.1 | 71.7 | 37.4 | 20.2 | −88.7% | −46.0% |
| QM31 | mul | 257.0 | 130.4 | 104.8 | 81.4 | −68.3% | −22.3% |
| M31 with QM31 | add | 138.0 | 57.6 | 38.3 | 21.6 | −84.3% | −43.6% |
| M31 with QM31 | sub | 138.8 | 57.2 | 38.2 | 21.8 | −84.3% | −42.9% |
| M31 with QM31 | mul | 125.0 | 59.0 | 37.5 | 20.8 | −83.4% | −44.5% |
| CM31 in QM31 | add | 107.8 | 50.2 | 35.3 | 20.3 | −81.2% | −42.5% |
| CM31 in QM31 | sub | 107.8 | 54.0 | 35.2 | 19.6 | −81.8% | −44.3% |
| CM31 in QM31 | mul | 117.1 | 60.4 | 42.0 | 24.9 | −78.7% | −40.7% |
| CM31 with QM31 | add | 151.5 | 62.1 | 39.1 | 24.0 | −84.2% | −38.6% |
| CM31 with QM31 | sub | 151.9 | 61.8 | 39.1 | 23.7 | −84.4% | −39.4% |
| CM31 with QM31 | mul | 230.4 | 77.0 | 55.5 | 37.8 | −83.6% | −31.9% |
| felt252 | define | 1735.3 | 78.7 | 46.2 | 42.3 | −97.6% | −8.4% |
| felt252 | add | 150.6 | 103.9 | 33.9 | 21.1 | −86.0% | −37.8% |
| felt252 | sub | 149.6 | 97.9 | 33.6 | 21.0 | −86.0% | −37.5% |
| felt252 | mul | 176.9 | 137.4 | 96.0 | 82.4 | −53.4% | −14.2% |
| Baby Bear | define | 230.9 | 62.7 | 37.3 | 84.4 | −63.4% | +126.3% |
| Baby Bear | add | 78.1 | 40.8 | 33.8 | 17.1 | −78.1% | −49.4% |
| Baby Bear | sub | 78.0 | 43.4 | 33.8 | 17.0 | −78.2% | −49.7% |
| Baby Bear | mul | 90.2 | 44.0 | 34.4 | 17.0 | −81.2% | −50.6% |
| Baby Bear quartic | define | 329.3 | 98.1 | 73.0 | 161.0 | −51.1% | +120.5% |
| Baby Bear quartic | add | 176.9 | 68.7 | 36.7 | 19.7 | −88.9% | −46.3% |
| Baby Bear quartic | sub | 176.8 | 71.3 | 36.5 | 19.7 | −88.9% | −46.0% |
| Baby Bear quartic | mul | 276.4 | 133.3 | 96.5 | 86.8 | −68.6% | −10.1% |
| Goldilocks | define | 147.7 | 50.3 | 37.3 | 84.3 | −42.9% | +126.0% |
| Goldilocks | add | 71.8 | 33.4 | 34.0 | 18.0 | −74.9% | −47.1% |
| Goldilocks | sub | 71.7 | 33.5 | 33.9 | 18.0 | −74.9% | −46.9% |
| Goldilocks | mul | 84.2 | 33.3 | 34.1 | 18.7 | −77.8% | −45.2% |
| Goldilocks quadratic | define | 212.3 | 94.6 | 82.8 | 166.0 | −21.8% | +100.5% |
| Goldilocks quadratic | add | 91.3 | 36.4 | 34.6 | 18.5 | −79.7% | −46.5% |
| Goldilocks quadratic | sub | 91.3 | 36.8 | 34.9 | 18.5 | −79.7% | −47.0% |
| Goldilocks quadratic | mul | 101.6 | 45.2 | 44.5 | 28.1 | −72.3% | −36.9% |

“CM31 in QM31” uses two CM31 inputs under a QM31 definition. “With” denotes operands of different widths.

## Correctness checks

The [mod-17 comparison](compare.sh) matched all 24,163,783 products. A separate one-off differential run used 1,152 tower definitions over odd moduli ranging from 1 to 512 bytes. All 146,880 additions, subtractions and multiplications agreed with Ori’s implementation, the previous Rust baseline and the parent proof branch (`3c470a76`). The 148,032 script-unit checks agreed with both earlier Rust revisions on our branch. Ori’s branch changes the pricing rules for some widths, so only its arithmetic results were compared.

The [Aeneas proof](aeneas/README.md) also passed on a clean extraction. As a negative control, changing the high coefficient product from `x[1] * y[1]` to `x[0] * y[1]` in a temporary copy allowed extraction but stopped the quadratic theorem from checking. The general recursive implementation and production coefficient backends remain outside the proof.

## Reproduction

Linux x86-64, Intel Core Ultra 9 285, Rust 1.95.0, locked release builds. The benchmarks ran serially on fixed cores. These are fresh measurements of all four versions using [Ori’s benchmark sources](https://github.com/someone235/rusty-kaspa/blob/a18a81d4ea86331b7e060428c1a4cd94c16a2fff/crypto/txscript/field-benchmarks.md).

- Previous Rust uses `d40e0ea13ea14a3fb976397d168b95b110d43ae5`.
- FLINT uses [`7dc8c09f1`](https://github.com/someone235/rusty-kaspa/commit/7dc8c09f1e2605fba6daa9f817ce5b8415ac9096).
- Ori’s Rust uses [`a18a81d4`](https://github.com/someone235/rusty-kaspa/commit/a18a81d4ea86331b7e060428c1a4cd94c16a2fff).
- The port uses `9ea18e7ef12690c94bc10c8aa06bcb967b8d70e9`.

Use a separate temporary checkout for each revision. Copy these three files from Ori’s Rust revision into the same relative paths before building. In both the previous Rust and port checkouts, append `#[cfg(test)] mod benchmarks;` to `crypto/txscript/src/field.rs`.

```text
crypto/txscript/src/field/benchmarks.rs
crypto/txscript/tests/stwo_cairo_verifier.rs
crypto/txscript/tests/stwo_cairo_verifier/benchmark.rs
```

Unset `STWO_PROOF_JSON` to use the bundled `recursion_proof_b1_q70.json`. All builds used the same fixture (SHA-256 `b0885b3fb42432795f9d36dd9693d23dffbf79008cbb33da7349d12148d7fe74`) and identical harness files. Build all variants before timing.

```sh
unset STWO_PROOF_JSON
cargo +1.95.0 test --locked --release -p kaspa-txscript --lib --test stwo_cairo_verifier --no-run
```

Run the printed library and integration test executables as follows, with their paths in `LIB` and `STWO`.

```sh
taskset -c 3 "$STWO" benchmark::sequential_script_verification --exact --ignored --nocapture --test-threads=1
taskset -c 3 "$STWO" benchmark::full_proof_verification --exact --ignored --nocapture --test-threads=1
taskset -c 5 "$LIB" field::benchmarks::stark_field_operations --exact --ignored --nocapture --test-threads=1
```

Each proof trial has three warmups and 54 timed executions. Each field trial uses batches of 256 calls, a warmup and five samples of at least 100 ms. The tables report the median of the trial medians. Percentages use the precision printed by the harness. For previous Rust (A), FLINT (B), Ori (C) and the port (D), proof orders were ABCD, DCBA, BADC, CDAB, BCAD, DACB. Field orders were ABCD, BCDA, CDAB.

This run covers proof and field performance for the supplied fixtures. It does not establish worst-case opcode pricing or measure the separate 22-transaction dispatch example.
