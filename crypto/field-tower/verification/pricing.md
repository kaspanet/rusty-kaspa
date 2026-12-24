# Field pricing for TN14

In the recorded TN14 rerun, all 168 metered scripts within the benchmark budget reached the 2× target. Before the adjustment, 150 reached it. The lowest median margin was 2.12× at 9 bytes and degree 32. All measurements are from one machine.

## What changed

The [field opcodes](../../txscript/src/field.rs) charge for the selected backend’s capacity in 64-bit limbs. The seven backends use 1, 2, 4, 8, 16, 32 or 64 limbs. A 17-byte modulus uses four limbs for pricing and still uses 17 bytes per encoded coefficient.

Dense towers repeat the base product many times. Each dense quadratic layer multiplies the product count by six, so a degree-16 tower built from four such layers schedules 1,296 base products. In the [previous benchmark](https://github.com/michaelsutton/rusty-kaspa/blob/19a43d6fa17a03d4a1f6543d24415df73d9f5edf/crypto/field-tower/verification/pricing.md), all 18 cases below target used two or four limbs. The minimum was 1.69× at nine bytes and degree 32.

The TN14 adjustment adds 25% to the base product charge on the two- and four-limb backends. Rounding up each product changes the two-limb charge from 218 to 273 units and the four-limb charge from 564 to 705 units. The fixed call and per-coefficient charges, definition, addition, subtraction and other backend rates retain their previous values. Raising prices can make existing transactions exceed their committed budgets.

## Verified operation counts

For a successfully constructed tower, Lean proves that the extracted `ResidueTower::operation_counts` selects the prefix of the requested byte width. It returns that prefix’s coefficient count and, for multiplication, the scheduled number of base products. A layer of degree $k$ with $n$ stored nonzero reduction terms multiplies the lower-level schedule by $k^2+(k-1)n$, with saturation at the counter’s maximum. The schedule uses a same-width multiplication before mixed-width shortcuts. Txscript’s unit formulas and the CPU margins below are separate from this theorem. [Count specification](aeneas/DescriptorSpec.lean), [production theorem statements](aeneas/ResidueTheorems.lean), [unit formulas](../../txscript/src/field.rs)

## Measurements

A margin of 1× means the charge matches the CPU cost at the measured Schnorr rate. The margin is `(units / 100,000) × Schnorr time / elapsed time`. Applying the new prices to the previous timings projected a 2.11× minimum for affected VM scripts. Rerunning them gave **2.12×**. The benchmark fits as many multiplications as possible into a fixed budget, so some scripts now execute fewer of them.

| Modulus bytes | Base multiplication units | Dense degree-16 multiplication units | Lowest VM margin |
| ---: | ---: | ---: | ---: |
| 9 | 2,182 → 2,237 | 298,652 → 369,932 | 1.69× → 2.12× |
| 16 | 2,182 → 2,237 | 298,652 → 369,932 | 1.77× → 2.22× |
| 17 | 3,372 → 3,513 | 760,572 → 943,308 | 2.23× → 2.83× |
| 32 | 3,372 → 3,513 | 760,572 → 943,308 | 1.83× → 2.28× |

Each cell shows the previous value followed by the new value. The margin column takes the minimum over the tested degrees and both parities at that width. The lowest individual trial margin for any in-budget script was 2.11×.

- The [VM benchmark](../../txscript/benches/field_pricing.rs) tested 176 scripts and checked every charge. 56 of the 168 in-budget scripts used the adjusted rates. Both parities at (bytes, degree) = (33, 64), (65, 32), (257, 8) and (257, 16) exceed 45 million units for setup plus one multiplication under both schedules. These eight ran as diagnostics only.
- The [isolated benchmark](../../txscript/src/field/pricing.rs) measured 596 operations. Exactly 58 multiplication cases changed price. The lowest margin across all isolated cases was 2.40× at 32 bytes and degree 16.
- The 70-query STWO replay retained 6,058,157 compute mass across 17 transactions. M31 uses the one-limb backend. Removing the transaction-size and output-script charges leaves 439.10 million committed script units, including 20.08 million for setup and 29.89–29.98 million per five-query batch. This excludes the per-input free allowance.

## Reproduction

Run from the repository root in release mode. Set `FIELD_PRICING_REVERSE=1` for the second pass of the isolated benchmark and append `-- --reverse` for the second VM pass.

```sh
cargo test --locked --release -p kaspa-txscript --lib field::pricing:: -- --ignored --nocapture --test-threads=1
cargo bench --locked -p kaspa-txscript --bench field_pricing
```

Linux x86-64, Intel Core Ultra 9 285, Rust 1.95.0, pinned to one performance core. Each figure uses three trials in forward, reverse and forward order. Each trial takes the median of five timed batches for isolated calls and seven for VM scripts. Margins use the median of the three ratios with each trial’s own prebuilt Schnorr reference, charged at [100,000 units](../../../consensus/core/src/mass/units.rs). These are CPU comparisons on one machine. They do not bound all inputs or measure the throughput of whole blocks.

- Isolated calls check 16 deterministic fixtures per case against `BigUint` before timing. Definition includes teardown. Arithmetic includes operand decoding, allocation and result encoding. The charge is looked up outside the timed loop. Extra cases use a high byte of 1 immediately above each transition.
- Each VM case runs one deterministic script repeatedly with a fresh engine. It defines the field once, pushes the initial element, then repeats a push and multiplication up to 2,048 times within a 45 million unit test budget. When a single operation with setup costs more, the benchmark runs it once with a higher limit and reports the full charge. Each script must consume exactly the predicted units. The sweep uses degrees 1 through 16 in powers of two, plus degree 32 for moduli up to 65 bytes and degree 64 for moduli up to 33 bytes.
