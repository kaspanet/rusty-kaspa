"""Print the fixture declarations for transaction.rs using Python 3.11+ and Cargo."""

import json
import re
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path

BENCH_DIR = Path(__file__).resolve().parent
WORKSPACE = BENCH_DIR.parents[3]

PROFILER = r"""
use slh_dsa::{ParameterSet, SigningKey, WOTS_STEPS, signature::{Signer, Verifier}};

fn find_fixture<P: ParameterSet>(seed_len: usize) {
    // Use the same seeds as bench_parameter_set in transaction.rs.
    let key = SigningKey::<P>::slh_keygen_internal(&[1; 32][..seed_len], &[2; 32][..seed_len], &[3; 32][..seed_len]);
    let mut counts = [0; 256];
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    let per_worker = counts.len().div_ceil(workers);
    std::thread::scope(|scope| {
        for (worker, chunk) in counts.chunks_mut(per_worker).enumerate() {
            let key = &key;
            scope.spawn(move || {
                for (index, count) in chunk.iter_mut().enumerate() {
                    let byte = (worker * per_worker + index) as u8;
                    let message = [byte; 32];
                    let signature = key.sign(&message);
                    WOTS_STEPS.set(0);
                    key.as_ref().verify(&message, &signature).unwrap();
                    *count = WOTS_STEPS.get();
                }
            });
        }
    });
    let max = *counts.iter().max().unwrap();
    assert!(max > 0);
    // Use the lowest message byte when several candidates tie.
    let byte = counts.iter().position(|&count| count == max).unwrap();
    println!("{byte} {max}");
}
"""


def instrument_slh_dsa(source, destination):
    shutil.copytree(source, destination)
    wots_path = destination / "src/wots.rs"
    wots = wots_path.read_text(encoding="utf-8")
    chain = "self.wots_chain(&sig.0[i], msg_i, W - 1 - msg_i, &adrs)"
    if wots.count(chain) != 1:
        raise RuntimeError(
            "Expected one WOTS+ verification chain call in slh-dsa/src/wots.rs"
        )
    # Record the number of rounds requested at the verification call site.
    count_steps = (
        "crate::WOTS_STEPS.with(|steps| steps.set(steps.get() + W - 1 - msg_i));"
    )
    wots_path.write_text(
        wots.replace(chain, f"{count_steps}\n            {chain}"), encoding="utf-8"
    )
    with (destination / "src/lib.rs").open("a", encoding="utf-8") as lib:
        lib.write("""
extern crate std;
std::thread_local! {
    /// Counts WOTS+ chain rounds during verification in this temporary crate.
    pub static WOTS_STEPS: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}
""")


def main():
    bench = (BENCH_DIR / "transaction.rs").read_text(encoding="utf-8")
    cases = re.findall(r"^\s*bench_tag!\((\w+), (\d+),", bench, re.MULTILINE)
    if not cases:
        raise RuntimeError("No bench_tag declarations found in transaction.rs")
    workspace_manifest = tomllib.loads(
        (WORKSPACE / "Cargo.toml").read_text(encoding="utf-8")
    )
    version = workspace_manifest["workspace"]["dependencies"]["slh-dsa"]["version"]

    # Resolve from the workspace's lockfile. The instrumentation and build both
    # use a temporary crate so the workspace and Cargo registry remain untouched.
    with tempfile.TemporaryDirectory(prefix="slh-dsa-fixtures-") as directory:
        project = Path(directory)
        (project / "src").mkdir()
        calls = "".join(
            f"    find_fixture::<slh_dsa::{tag}>({seed_len});\n"
            for tag, seed_len in cases
        )
        (project / "src/main.rs").write_text(
            f"{PROFILER}\nfn main() {{\n{calls}}}\n", encoding="utf-8"
        )
        manifest = project / "Cargo.toml"
        manifest_prefix = '[package]\nname = "slh-dsa-fixtures"\nversion = "0.0.0"\nedition = "2024"\n[dependencies]\n'
        manifest.write_text(
            manifest_prefix
            + f'slh-dsa = {{ version = "{version}", default-features = false }}\n',
            encoding="utf-8",
        )
        shutil.copyfile(WORKSPACE / "Cargo.lock", project / "Cargo.lock")
        metadata = json.loads(
            subprocess.check_output(
                [
                    "cargo",
                    "metadata",
                    "--format-version",
                    "1",
                    "--manifest-path",
                    str(manifest),
                ],
                cwd=WORKSPACE,
            )
        )
        (slh_dsa,) = (
            package for package in metadata["packages"] if package["name"] == "slh-dsa"
        )
        instrument_slh_dsa(Path(slh_dsa["manifest_path"]).parent, project / "slh-dsa")
        manifest.write_text(
            manifest_prefix
            + 'slh-dsa = { path = "slh-dsa", default-features = false }\n',
            encoding="utf-8",
        )
        command = [
            "cargo",
            "run",
            "--release",
            "--manifest-path",
            str(manifest),
            "--target-dir",
            str(project / "target"),
        ]
        with subprocess.Popen(
            command, cwd=WORKSPACE, stdout=subprocess.PIPE, text=True
        ) as profiler:
            for (tag, seed_len), line in zip(cases, profiler.stdout, strict=True):
                byte, steps = map(int, line.split())
                print(
                    f"    bench_tag!({tag}, {seed_len}, 0x{byte:02x}); // {steps:,} steps",
                    flush=True,
                )
            if profiler.wait():
                raise RuntimeError("SLH-DSA fixture profiler failed")


if __name__ == "__main__":
    main()
