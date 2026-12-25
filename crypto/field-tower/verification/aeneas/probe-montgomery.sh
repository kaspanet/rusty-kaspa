#!/usr/bin/env bash
# Diagnose extraction of the historical crypto-bigint Montgomery and encoding loops.
set -euo pipefail

if [[ $# != 1 && $# != 2 ]] || [[ ! ${2:-reduction} =~ ^(reduction|encoding)$ ]]; then
    printf '%s\n' 'Usage: probe-montgomery.sh NEW_OUTPUT_DIRECTORY [reduction|encoding]' >&2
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
case ${2:-reduction} in
    reduction) root=crate::uint::modular::reduction::montgomery_reduction ;;
    encoding) root=crate::uint::Uint::write_le_bytes ;;
esac

# Reuse the same pinned archives and build flags as the historical limb extraction.
"$script_dir/extract-limbs.sh" "$out/limbs"
cd -- "$out/limbs/crypto-bigint-0.5.2"
if ! charon rustc --preset=aeneas --sysroot=default --error-on-warnings \
    --start-from "$root" --dest-file "$out/montgomery.llbc" \
    -- src/lib.rs --crate-name crypto_bigint --crate-type lib --edition 2021 \
    --extern "subtle=$out/limbs/libsubtle.rlib" --target x86_64-unknown-linux-gnu \
    -C overflow-checks=yes --out-dir "$out" >"$out/charon.log" 2>&1; then
    cat "$out/charon.log" >&2
    exit 1
fi
aeneas -backend lean -namespace FieldMontgomery -dest "$out" \
    -no-progress-bar -loops-to-rec -warnings-as-errors "$out/montgomery.llbc" \
    2>&1 | tee "$out/aeneas.log"
