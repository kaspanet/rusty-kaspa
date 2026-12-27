# `sighash_standard`

Which standard P2SH transactions take the longest to execute within TN14 block mass limits?

Each spending input carries its redeem script, so every additional opcode consumes transient mass. The benchmark varies calls per input, sighash flags and transaction size to compare repeated cache hits with first-time hashes across many inputs. The mining crate checks the selected workloads against TN14 mempool policy in a separate test. For custom scripts stored in spent UTXOs, see [`sighash_density`](sighash-density.md).

## Per-script cache

The VM caches the digest for each validated sighash flag until the next script begins. The TN14 signature hashing helpers are unchanged. Across the 23 selected workloads, `v0_7_PrimeSix_1000` had the highest median at **11.45 ms** for 23,933 calls over 3,419 inputs. Each input used all six flags and repeated one. The six-call case took **11.24 ms** and the single-input case with 124,924 identical flags took **8.60 ms**. Each median covers 21 samples.

Measurements used Rust 1.95.0 in release mode with thin LTO disabled on logical CPU 3 of an Intel Core Ultra 9 275HX. Each workload ran once before sampling.

Workload order rotates across samples.

Only the loop calling TxScriptEngine::execute() is timed. It includes P2SH decoding, copying and script-hash verification, redeem-script execution, resource metering and final stack checks. Transactions, caches, contexts and VM instances are constructed before the timer. Standardness, fee, storage and mass checks occur outside the timer. Every timed sample starts with fresh transaction caches and enforces input.compute_commit.allowed_script_units(). Actual script units are verified after execution.

## Workloads

All 23 final workloads passed the actual TN14 mempool standardness checks in isolation and context, together with the mempool mass-limit checks, using accept_non_standard=false. The test uses the same fixture builder as the benchmark. It also checks that fee and non-contextual mass information are present. Each P2SH redeem script has zero counted signature operations because the current p2sh_sig_scanner does not count OpSigHash. All funding scriptPubKeys are standard P2SH, and all signature scripts satisfy the consensus size limit.

These synthetic transactions have zero outputs, which the current standardness and consensus rules permit. Their input values become fees. Each funding input has 100,000,000 sompi, so every transaction pays more than the default minimum relay fee of 100 sompi per normalized gram. Synthetic funding UTXOs are supplied directly to the local benchmark and represent outputs from earlier blocks.

The six-call workload `v0_6_PrimeSix_1000` uses a 17-byte redeem script in each input. Its signature script is an 18-byte canonical data push, and its funding scriptPubKey is 35-byte P2SH. Each v0 input therefore contributes 70 estimated transaction bytes. Transactions have 1,000, 1,000, 1,000 and 566 inputs, respectively. Their compute masses are 70,094, 70,094, 70,094 and 39,714. The fee checks accept all four.

Each input requests NONE, SINGLE, ALL|ANYONECANPAY, NONE|ANYONECANPAY and SINGLE|ANYONECANPAY, discards those results, and requests ALL. Thus all 21,396 calls in this case are initial cache misses. P2SH uses 2*17+33=67 script units and the six pushed hashes use 192, for **259 script units per input**. Committed SigopCount is zero, so each VM enforces the consensus free allowance of 9,999 units. The v1 counterpart has 3,467 inputs, uses 250,000 compute mass and the entire 1,000,000 transient limit.

For repeated ALL calls, an initial OpTrue supplies flag 1. Pairs of OpSigHash OpTrue OpSigHash OpEqual leave flag 1 for the next pair. The largest v0 transaction tested places 124,924 calls in one input with a 249,849-byte redeem script. Its committed SigopCount(46) allows 4,609,999 script units, covering the observed 4,559,761. Compute mass is 296,000 and transient mass is 1,000,000.

## Running the benchmark

The [benchmark entry point](../../crypto/txscript/benches/sighash_standard.rs) and [shared fixtures](../../crypto/txscript/benches/support/sighash_standard.rs) reproduce these workloads. The [policy test](../../mining/src/mempool/check_transaction_standard.rs) uses the real mempool checks. See the [workload metadata](sighash-standard-workloads.txt) for mass details.

```bash
CARGO_PROFILE_RELEASE_LTO=false taskset -c 3 cargo bench --locked -p kaspa-txscript --bench sighash_standard -- --samples 21
cargo test --locked -p kaspa-mining --lib sighash_pricing_workloads_pass_standardness_and_mempool_limits
```

Use `--sweep` to explore more workloads or `--filter SUBSTRING` to select workloads by name.
