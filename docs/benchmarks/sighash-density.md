# `sighash_density`

How many `OpSigHash` calls can fit within TN14 block mass limits, and how long do they take?

The calls live in custom locking scripts stored in earlier UTXOs. Their bytes do not count toward the spending block's transient mass. These scripts are nonstandard, so this benchmark covers transactions a miner can include directly. It varies script size and sighash flags because the densest workload may differ from the slowest one. For workloads that pass TN14 mempool policy, see [`sighash_standard`](sighash-standard.md).

## Per-script cache

The VM caches the digest for each validated sighash flag until the next script begins. The TN14 signature hashing helpers are unchanged. Across the ten workloads, `legacy_prime_six` had the highest median at **36.83 ms** for 371,483 calls over 4,798 inputs. The 10 KB fixed-flag workload took **17.66 ms**. Each median covers 11 samples.

Measurements used Rust 1.95.0 in release mode with thin LTO disabled on logical CPU 3 of an Intel Core Ultra 9 275HX. Each workload ran once before sampling.

Only the sequential calls to `TxScriptEngine::execute()` are timed. Each sample starts with fresh caches. Transaction and VM setup and script-unit checks happen outside the timed loop.

## Workloads

All workloads have zero storage mass. They retain zero outputs, which consensus permits, so the synthetic inputs become transaction fees. The funding UTXOs are supplied directly to the local benchmark. Their creation belongs to earlier blocks. Each spent script is at most 10,000 bytes. Each transaction has at most 1,000 inputs, every committed budget is encoded in the input, and every measured VM run uses input.compute_commit.allowed_script_units(). The benchmark checks compute, transient and storage mass using TESTNET14_PARAMS and the consensus MassCalculator. All VM runs succeeded and their actual script units matched the construction's expected units.

The fixed-flag construction starts with OpTrue and repeats OpSigHash OpTrue OpSigHash OpEqual. Equality of two identical digests produces byte 1, which supplies the next SIG_HASH_ALL flag. An odd final call leaves its digest for the final truth check. This achieves approximately two script bytes per hash. Literal flag pushes are unmetered. Every hash pushes 32 charged bytes, each equality pushes one charged byte, and spent script bytes beyond 35 incur 100 script units per byte.

For N calls, the unseeded fixed-flag script length is 2N plus one byte when N is even. Its required units are 32N + floor(N/2) + 100 max(length - 35, 0). Budget 0 supports 57 calls and budget 1 supports 101. Moving the initial OpTrue into a one-byte signature script saves one spent-script byte and its 100-unit surcharge, allowing 58 calls at budget 0. The final v1 block uses 49 such seeds, and the v0 block uses 33, consuming the residual mass and transient room.

The single v1 transaction allocates 4,459 compute-budget units over 1,000 inputs with exact integer knapsack optimization. Its distribution is 961 inputs at budget 1, 36 at budget 88, one at budget 102, and two at budget 114. It reaches 249,776 calls with compute mass 499,994.

The v1 block has 2,500 inputs at budget 1 and 2,120 at budget 0. Among the latter, 49 use a signature-script seed. The legacy block uses the equivalent consensus SigopCount allowance, since TN14 enables OpSigHash for both transaction versions. Exact knapsack allocation gives 4,738 inputs at SigopCount(0), 58 at SigopCount(4), and two at SigopCount(9). Among the zero-count inputs, 33 use seeds. Both blocks consume compute mass 499,999 and transient mass 999,996.

The rotating cases cycle either four compact flags or all six valid flags. The cases named prime_six compute the five non-ALL hashes first, then execute the dense ALL chain. Each input incurs all six initial cache misses and then repeated hits. The large_spk cases use 10 KB scripts on most inputs. For large_spk_fixed, 43 inputs have budget 115 and the last has budget 29. For large_spk_six_flags, 45 inputs have budget 110 and the last has budget 24.

The budget allocation is optimal for the chosen script family and input count. The search does not establish an upper bound on execution time for every valid block.

## Running the benchmark

The reproducible benchmark is [sighash_density.rs](../../crypto/txscript/benches/sighash_density.rs). The [workload details](sighash-density-workloads.txt) include per-transaction masses and budget histograms.

Run from this worktree with CPU affinity applied to the benchmark process.

```bash
CARGO_PROFILE_RELEASE_LTO=false taskset -c 3 cargo bench --locked -p kaspa-txscript --bench sighash_density -- --samples 11
```
