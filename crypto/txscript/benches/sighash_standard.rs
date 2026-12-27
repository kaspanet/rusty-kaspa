#![allow(clippy::arithmetic_side_effects)]
//! Which standard P2SH transactions take the longest to execute within TN14 block mass limits?
//!
//! Each spending input carries its redeem script, so every additional opcode consumes transient
//! mass. The benchmark varies calls per input, sighash flags and transaction size to compare
//! repeated cache hits with first-time hashes across many inputs. The mining crate checks the
//! selected workloads against TN14 mempool policy in a separate test.
//!
//! Only sequential script execution is timed. Each input uses its committed VM budget.
//! For custom scripts stored in spent UTXOs, see `sighash_density`.
//!
//! `cargo bench -p kaspa-txscript --bench sighash_standard -- --samples 21`

#[allow(dead_code, clippy::arithmetic_side_effects)]
#[path = "support/sighash_standard.rs"]
mod fixtures;
use fixtures::{Workload, sweep_specs, workloads};
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let samples = args.iter().position(|s| s == "--samples").map(|i| args[i + 1].parse::<usize>().unwrap()).unwrap_or(21);
    let filter = args.iter().position(|s| s == "--filter").map(|i| args[i + 1].clone());
    assert!(samples > 0);
    println!("workload,sample,execution_ms");
    if args.iter().any(|s| s == "--sweep") {
        for spec in sweep_specs() {
            if filter.as_ref().is_some_and(|f| !spec.label().contains(f)) {
                continue;
            }
            let workload = Workload::build(spec);
            eprintln!("workload {}", workload.describe());
            workload.execute();
            let mut times = (0..samples).map(|i| sample(&workload, i)).collect::<Vec<_>>();
            summary(&workload, &mut times);
        }
    } else {
        let selected = workloads().into_iter().filter(|w| filter.as_ref().is_none_or(|f| w.name.contains(f))).collect::<Vec<_>>();
        for w in &selected {
            eprintln!("workload {}", w.describe());
            w.execute();
        }
        let mut times = vec![Vec::new(); selected.len()];
        for i in 0..samples {
            for offset in 0..selected.len() {
                let index = (i + offset) % selected.len();
                times[index].push(sample(&selected[index], i));
            }
        }
        for (w, times) in selected.iter().zip(&mut times) {
            summary(w, times);
        }
    }
}
fn sample(workload: &Workload, index: usize) -> f64 {
    let ms = workload.execute();
    println!("{},{},{ms:.6}", workload.name, index + 1);
    ms
}
fn summary(workload: &Workload, times: &mut [f64]) {
    times.sort_by(f64::total_cmp);
    eprintln!(
        "result {} median_ms={:.6} min_ms={:.6} max_ms={:.6}",
        workload.name,
        times[times.len() / 2],
        times[0],
        times[times.len() - 1]
    );
}
