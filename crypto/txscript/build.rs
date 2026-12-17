use std::env;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

#[path = "src/opcodes/wots_c_params.rs"]
mod wots_c_params;
use wots_c_params::{CHAIN_KEY_CONTEXT, CHAINS, MAX_DIGIT};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/opcodes/wots_c_params.rs");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let mut output = BufWriter::new(File::create(out_dir.join("wots_c_hashers.rs"))?);

    writeln!(output, "const CHAIN_HASHERS: &[[TweakHasher; MAX_DIGIT]; CHAINS] = &[")?;
    for chain in 0..CHAINS {
        writeln!(output, "    [")?;
        for step in 0..MAX_DIGIT {
            let key = blake3::derive_key(CHAIN_KEY_CONTEXT, &[chain as u8, step as u8]);
            writeln!(output, "        TweakHasher({key:?}),")?;
        }
        writeln!(output, "    ],")?;
    }
    writeln!(output, "];")?;

    let message_key = blake3::derive_key("Kaspa WOTS+C BLAKE3 message key v1", &[]);
    let compression_key = blake3::derive_key("Kaspa WOTS+C BLAKE3 compression key v1", &[]);
    writeln!(output, "const MESSAGE_HASHER: TweakHasher = TweakHasher({message_key:?});")?;
    writeln!(output, "const COMPRESSION_HASHER: TweakHasher = TweakHasher({compression_key:?});")?;
    output.flush()
}
