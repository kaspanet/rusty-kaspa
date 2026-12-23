# Pricing at field backend boundaries

**34 of 176 metered scripts fell below the original 2× calibration target.** All stayed above 1× in this sample. The tightest margin was **1.46×** at a 17-byte modulus and total degree 64. That script defined a dense tower and executed two multiplications in 4.68 ms for 34,470,291 script units. At the measured rate, meeting 2× on that case alone would require about 37% more units.

The margin is `(units / 100,000) × Schnorr time / measured time`. At 1× the charge matches the CPU time of an equivalent number of Schnorr checks. The [original calibration](../../txscript/src/field.rs) aimed for twice that charge. These measurements use the existing constants and bill each group of eight modulus bytes as one limb, rounded up.

## Where time and price diverge

The largest jump is at **8 → 9 bytes**, where multiplication switches from native integers to `ruint`. At 4 → 5 bytes the native intermediate widens from 64 to 128 bits. From 8 → 9 bytes onward, each transition doubles the backend capacity and adds one billed limb. A dense quadratic layer schedules six lower-level products, so four layers (degree 16) repeat the base product 1,296 times.

| Modulus bytes | Base mul, ns | Degree 16 mul, µs | Time ratio, degree 16 | Unit ratio, degree 16 | VM margin, degree 16 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 4 → 5 | 18.1 → 29.6 | 3.2 → 3.5 | 1.08× | 1.00× | 10.06× → 9.50× |
| 8 → 9 | 17.4 → 54.0 | 3.3 → 30.3 | 9.04× | 1.78× | 9.81× → 1.98× |
| 16 → 17 | 39.7 → 86.3 | 29.4 → 61.4 | 2.08× | 1.66× | 1.94× → 1.68× |
| 32 → 33 | 80.6 → 150.8 | 78.6 → 118.1 | 1.50× | 1.43× | 1.94× → 1.75× |
| 64 → 65 | 179.9 → 296.5 | 195.8 → 260.8 | 1.33× | 1.24× | 2.46× → 2.31× |
| 128 → 129 | 500.8 → 680.7 | 601.4 → 693.0 | 1.15× | 1.12× | 3.11× → 2.99× |
| 256 → 257 | 1,738.2 → 2,045.5 | 2,202.1 → 2,283.4 | 1.04× | 1.06× | 3.73× → 3.85× |

The time and unit ratios use isolated calls, taking the slower of the full-width odd and even medians at each width. The last column uses the lower margin of the two metered scripts. The VM includes definition, decoding the script, stack work, charging, arithmetic and output bytes. A script that fits only one or two multiplications also pays the full definition cost.

The [isolated benchmark](../../txscript/src/field/pricing.rs) recorded minimum margins of 8.85× for definition, 9.08× for addition, 8.97× for subtraction and 1.59× for multiplication across 596 cases. Of these, 12 fell below 2×, all dense multiplications. In the [VM benchmark](../../txscript/benches/field_pricing.rs), the widths below 2× were 9, 16, 17, 32 and 33 bytes. Both odd and even moduli appeared among the tightest cases.

| Total degree | 1 | 2 | 4 | 8 | 16 | 32 | 64 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Lowest VM margin | 3.98× | 2.87× | 2.09× | 1.66× | 1.68× | 1.55× | 1.46× |

**Recommendation.** Recalibrate the per-product term for dense towers before relying on a 2× margin. Start with widths of two to five limbs. Check additional widths within those limb counts, sparse rules and other CPU families before setting a new price. A blanket increase would also raise the cost of native M31 arithmetic, where the four-byte fixtures had much larger margins.

## Reproduction

Run from the repository root in release mode. Set `FIELD_PRICING_REVERSE=1` for the second pass of the isolated benchmark and append `-- --reverse` for the second VM pass.

```sh
cargo test --locked --release -p kaspa-txscript --lib field::pricing:: -- --ignored --nocapture --test-threads=1
cargo bench --locked -p kaspa-txscript --bench field_pricing
```

Linux x86-64, Intel Core Ultra 9 285, Rust 1.95.0, pinned to one performance core. Each figure uses three trials in forward, reverse and forward order. Each trial takes the median of five timed batches for isolated calls and seven for VM scripts. Margins use the median of the three ratios with each trial’s own prebuilt Schnorr reference, charged at [100,000 units](../../../consensus/core/src/mass/units.rs). These are CPU comparisons on one machine. They do not bound all inputs or measure the throughput of whole blocks.

- Isolated calls check 16 deterministic fixtures per case against `BigUint` before timing. Definition includes teardown. Arithmetic includes operand decoding, allocation and result encoding. The charge is looked up outside the timed loop. Extra cases use a high byte of 1 immediately above each transition.
- Each VM case runs one deterministic script repeatedly with a fresh engine. It defines the field once, pushes the initial element, then repeats a push and multiplication up to 2,048 times within a 45 million unit test budget. Each script must consume exactly the predicted units. The sweep uses degrees 1 through 16 in powers of two, plus degree 32 for moduli up to 65 bytes and degree 64 for moduli up to 33 bytes.
- A separate comparison with [Ori’s Rust implementation](https://github.com/someone235/rusty-kaspa/tree/a18a81d4ea86331b7e060428c1a4cd94c16a2fff/crypto/txscript/src) matched 293,760 arithmetic results and 296,064 charges on 2,304 shared tower definitions. The [degree cap](../src/lib.rs) here is 256. A single level still uses one byte and tops out at 255.
