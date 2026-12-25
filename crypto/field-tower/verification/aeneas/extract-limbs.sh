#!/usr/bin/env bash
# Check and extract the historical crypto-bigint implementation on x86-64.
set -euo pipefail

if [[ $# != 1 ]]; then
    printf '%s\n' 'Usage: extract-limbs.sh NEW_OUTPUT_DIRECTORY' >&2
    exit 2
fi

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
tool_home=${AENEAS_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/kaspa-field-tower/aeneas-6aaefc2}
if [[ ! -x $tool_home/bin/charon || ! -x $tool_home/bin/aeneas || ! -d $tool_home/rustup ]]; then
    printf 'Pinned tools are required. Run %s/setup.sh first.\n' "$script_dir" >&2
    exit 1
fi
tool_home=$(cd -- "$tool_home" && pwd -P)
export RUSTUP_HOME="$tool_home/rustup"
export PATH="$tool_home/bin:${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
export RUSTUP_TOOLCHAIN=nightly-2026-11-25

mkdir -- "$1"
out=$(cd -- "$1" && pwd -P)
cd -- "$out"
unpack_crate() {
    local archive="$tool_home/archives/$1-$2.crate" checksum
    checksum=$(awk -v archive="${archive##*/}" '$2 == archive { print $1 }' "$script_dir/historical-limbs.sha256")
    if [[ ! -f $archive || ! $checksum =~ ^[a-f0-9]{64}$ ]]; then
        printf 'Expected %s %s in historical-limbs.sha256 and the setup cache. Run setup.sh.\n' "$1" "$2" >&2
        exit 1
    fi
    printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check
    tar --extract --file "$archive" --no-same-owner
}
unpack_crate crypto-bigint 0.5.2
unpack_crate subtle 2.6.1

# Match the historical workspace's default-features = false, including for subtle.
target=x86_64-unknown-linux-gnu
rustup run "$RUSTUP_TOOLCHAIN" rustc subtle-2.6.1/src/lib.rs --crate-name subtle \
    --crate-type rlib --edition 2018 --target "$target" -C overflow-checks=yes -o libsubtle.rlib
cd -- crypto-bigint-0.5.2
if ! charon rustc --preset=aeneas --sysroot=default --error-on-warnings \
    --start-from crate::uint::modular::reduction::muladdcarry \
    --start-from crate::limb::Limb::adc --start-from crate::limb::Limb::mac \
    --start-from crate::limb::Limb::sbb --start-from crate::uint::Uint::from_le_slice \
    --dest-file "$out/muladd.llbc" -- src/lib.rs --crate-name crypto_bigint --crate-type lib \
    --edition 2021 --extern "subtle=$out/libsubtle.rlib" --target "$target" \
    -C overflow-checks=yes --out-dir "$out" >"$out/charon.log" 2>&1; then
    cat "$out/charon.log" >&2
    exit 1
fi

if ! aeneas -backend lean -namespace Reduction -dest "$out" -no-progress-bar \
    -loops-to-rec -warnings-as-errors "$out/muladd.llbc" >"$out/aeneas.log" 2>&1; then
    cat "$out/aeneas.log" >&2
    exit 1
fi
printf 'Extracted %s\n' "$out/Muladd.lean"
