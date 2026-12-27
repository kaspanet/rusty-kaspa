# `sighash_standard`

Which standard P2SH transactions take the longest to execute within TN14 block mass limits?

Each spending input carries its redeem script, so every additional opcode consumes transient mass. The benchmark varies calls per input, sighash flags and transaction size to compare repeated cache hits with first-time hashes across many inputs. The mining crate checks the selected workloads against TN14 mempool policy in a separate test. For custom scripts stored in spent UTXOs, see [`sighash_density`](sighash-density.md).

The slowest patched standard OpSigHash workload found in this search took **11.366 ms** per block. It contains four v0 P2SH transactions with 3,566 inputs and 21,396 calls. Each input computes all six valid sighashes once. Compute mass is 249,996 and transient mass is 999,984. These transactions are limited by transient bytes.

All 23 final workloads passed the actual TN14 mempool standardness checks in isolation and context, together with the mempool mass-limit checks, using accept_non_standard=false. The test uses the same fixture builder as the benchmark. It also checks that fee and non-contextual mass information are present. Each P2SH redeem script has zero counted signature operations because the current p2sh_sig_scanner does not count OpSigHash. All funding scriptPubKeys are standard P2SH, and all signature scripts satisfy the consensus size limit.

These synthetic transactions have zero outputs, which the current standardness and consensus rules permit. Their input values become fees. Each funding input has 100,000,000 sompi, so every transaction pays more than the default minimum relay fee of 100 sompi per normalized gram. Synthetic funding UTXOs are supplied directly to the local benchmark and represent outputs from earlier blocks.

The baseline is tn14 at e14645cb9ff99d0d01ad10f3ac5833a7791ee2ff. The patched build adds the per-input, per-flag signature hash cache. Both binaries used Rust 1.95.0 release optimization with thin LTO disabled, on the same Intel Core Ultra 9 275HX logical CPU 3. Each workload receives one warmup, followed by 21 samples. Workload order rotates across samples to reduce effects from contiguous measurement batches. The table reports medians.

Only the loop calling TxScriptEngine::execute() is timed. It includes P2SH decoding, copying and script-hash verification, redeem-script execution, resource metering and final stack checks. Transactions, caches, contexts and VM instances are constructed before the timer. Standardness, fee, storage and mass checks occur outside the timer. Every timed sample starts with fresh transaction caches and enforces input.compute_commit.allowed_script_units(). Actual script units are verified after execution.

An initial sweep tested 474 combinations of transaction version, calls per input, flag pattern and maximum inputs per transaction. It covered four script patterns and grouping limits of 1, 16 and 1,000 inputs. Followup measurements included four cases using an alternative comparison pattern and scripts sized to consume the remaining block transient capacity. The final comparison contains 23 selected workloads. This is a search over these constructions and does not prove a global runtime maximum over all standard scripts.

| Workload | Transactions / inputs | Calls | Compute mass | Transient mass | Baseline ms | Patched ms |
|---|---:|---:|---:|---:|---:|---:|
| v0_6_FoldSix_1000 | 4 / 3,419 | 20,514 | 249,963 | 999,852 | 10.900 | 11.195 |
| v1_6_FoldSix_1000 | 4 / 3,328 | 19,968 | 249,976 | 999,904 | 10.261 | 10.559 |
| v0_8_FoldSix_1000 | 4 / 3,241 | 25,928 | 249,933 | 999,732 | 13.300 | 11.114 |
| v1_8_FoldSix_1000 | 4 / 3,159 | 25,272 | 249,937 | 999,748 | 12.658 | 10.453 |
| v0_6_PrimeSix_1000 | 4 / 3,566 | 21,396 | 249,996 | 999,984 | 10.825 | 11.366 |
| v0_7_PrimeSix_1000 | 4 / 3,419 | 23,933 | 249,963 | 999,852 | 12.003 | 11.214 |
| v0_8_PrimeSix_1000 | 4 / 3,373 | 26,984 | 249,978 | 999,912 | 13.051 | 11.175 |
| v0_10_PrimeSix_1000 | 4 / 3,200 | 32,000 | 249,976 | 999,904 | 15.294 | 11.064 |
| v0_12_PrimeSix_1000 | 4 / 3,044 | 36,528 | 249,984 | 999,936 | 17.318 | 10.951 |
| v0_16_PrimeSix_1000 | 3 / 2,774 | 44,384 | 249,942 | 999,768 | 20.558 | 10.749 |
| v0_20_PrimeSix_1000 | 3 / 2,548 | 50,960 | 249,986 | 999,944 | 23.137 | 10.499 |
| v0_8_PrimeSix_16 | 196 / 3,129 | 25,032 | 249,970 | 999,880 | 12.314 | 10.294 |
| v0_7_RotateSix_1000 | 4 / 3,467 | 24,269 | 250,000 | 1,000,000 | 11.888 | 11.165 |
| v1_6_PrimeSix_1000 | 4 / 3,467 | 20,802 | 250,000 | 1,000,000 | 10.156 | 10.597 |
| v1_8_PrimeSix_1000 | 4 / 3,284 | 26,272 | 249,960 | 999,840 | 12.375 | 10.642 |
| v1_12_PrimeSix_1000 | 3 / 2,972 | 35,664 | 249,930 | 999,720 | 16.345 | 10.463 |
| v1_600_PrimeSix_1000 | 1 / 198 | 118,800 | 289,570 | 999,880 | 50.464 | 8.830 |
| v0_273_EqualAll_1000 | 1 / 415 | 113,295 | 249,509 | 998,036 | 49.779 | 8.229 |
| v1_273_EqualAll_1000 | 1 / 414 | 113,022 | 249,736 | 998,944 | 48.353 | 8.188 |
| v0_124924_EqualAll_1000 | 1 / 1 | 124,924 | 296,000 | 1,000,000 | 55.083 | 8.775 |
| v1_124923_EqualAll_1000 | 1 / 1 | 124,923 | 295,499 | 999,996 | 52.798 | 8.779 |
| v0_124922_PrimeSix_1000 | 1 / 1 | 124,922 | 296,000 | 1,000,000 | 54.907 | 8.843 |
| v1_124920_PrimeSix_1000 | 1 / 1 | 124,920 | 295,498 | 999,992 | 53.033 | 8.799 |

The slowest patched case uses a 17-byte redeem script in each input. Its signature script is an 18-byte canonical data push, and its funding scriptPubKey is 35-byte P2SH. Each v0 input therefore contributes 70 estimated transaction bytes. Transactions have 1,000, 1,000, 1,000 and 566 inputs, respectively. Their compute masses are 70,094, 70,094, 70,094 and 39,714. The fee checks accept all four.

Each input requests NONE, SINGLE, ALL|ANYONECANPAY, NONE|ANYONECANPAY and SINGLE|ANYONECANPAY, discards those results, and requests ALL. Thus all 21,396 calls in this case are initial cache misses. P2SH uses 2*17+33=67 script units and the six pushed hashes use 192, for **259 script units per input**. Committed SigopCount is zero, so each VM enforces the consensus free allowance of 9,999 units. The v1 counterpart has 3,467 inputs, uses 250,000 compute mass and the entire 1,000,000 transient limit, and takes 10.597 ms with the cache patch.

For repeated ALL calls, an initial OpTrue supplies flag 1. Pairs of OpSigHash OpTrue OpSigHash OpEqual leave flag 1 for the next pair. The largest v0 transaction in the comparison places 124,924 calls in one input with a 249,849-byte redeem script. Its committed SigopCount(46) allows 4,609,999 script units, covering the observed 4,559,761. Compute mass is 296,000 and transient mass is 1,000,000. This is the slowest baseline case at 55.083 ms, and the patched build takes 8.775 ms.

The six-miss case has no repeated hashes to benefit from memoization and shows cache initialization overhead, increasing from 10.825 ms to 11.366 ms. The repeated-call case benefits substantially. Pricing was left unchanged.

The [benchmark entry point](../../crypto/txscript/benches/sighash_standard.rs) and [shared fixtures](../../crypto/txscript/benches/support/sighash_standard.rs) reproduce these workloads. The [policy test](../../mining/src/mempool/check_transaction_standard.rs) uses the real mempool checks. The [final samples](sighash-standard-samples.csv), [initial sweep samples](sighash-standard-sweep.csv), and [workload metadata](sighash-standard-workloads.txt) retain the measurements and mass details.

```bash
CARGO_PROFILE_RELEASE_LTO=false taskset -c 3 cargo bench --locked -p kaspa-txscript --bench sighash_standard -- --samples 21
cargo test --locked -p kaspa-mining --lib sighash_pricing_workloads_pass_standardness_and_mempool_limits
```

The benchmark also accepts --sweep and --filter followed by a workload-label substring. The current sweep includes the followup folded-comparison family in addition to the original four families. The two comparison executables were built in the same temporary copy of tn14 with the benchmark added, substituting only sighash.rs and sighash_type.rs between the baseline and patched versions. Both emitted identical workload metadata. The policy test, Clippy with warnings denied, and formatting checks passed.
