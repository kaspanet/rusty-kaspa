#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 ]]; then
    printf '%s\n' 'Usage: extract.sh NEW_OUTPUT_DIRECTORY' >&2
    exit 2
fi

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
crate_dir=$(cd -- "$script_dir/../.." && pwd -P)
tool_home=${AENEAS_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/kaspa-field-tower/aeneas-6aaefc2}
if [[ ! -x $tool_home/bin/charon || ! -x $tool_home/bin/aeneas || ! -d $tool_home/rustup ]]; then
    printf 'Pinned tools are required. Run %s/setup.sh first.\n' "$script_dir" >&2
    exit 1
fi
tool_home=$(cd -- "$tool_home" && pwd -P)
export RUSTUP_HOME="$tool_home/rustup"
export PATH="$tool_home/bin:${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"

charon="$tool_home/bin/charon"
aeneas="$tool_home/bin/aeneas"
charon_version=$("$charon" version)
aeneas_version=$("$aeneas" -version)
rust_toolchain=$("$charon" toolchain-version)
if [[ $charon_version != '0.1.343 (bea3fcc27f625ee05ffe2a1acd1d761e8d2f32b9)' ||
    $aeneas_version != 'aeneas nightly-2026.12.23-6aaefc2' || $rust_toolchain != nightly-2026-11-25 ]]; then
    printf 'Unexpected tool versions. Run %s/setup.sh for the pinned tools.\n' "$script_dir" >&2
    printf '%s\n' "$charon_version" "$aeneas_version" "$rust_toolchain" >&2
    exit 1
fi
rustc_version=$(rustup run "$rust_toolchain" rustc --version) || {
    printf 'Pinned Rust is required. Run %s/setup.sh first.\n' "$script_dir" >&2
    exit 1
}

export RUSTUP_TOOLCHAIN="$rust_toolchain"

mkdir -- "$1"
output_dir=$(cd -- "$1" && pwd -P)
mkdir -- "$output_dir/rust"
cd -- "$crate_dir"
{
    printf 'Charon %s\n%s\n%s\n' "$charon_version" "$aeneas_version" "$rustc_version"
    sha256sum src/lib.rs
} >"$output_dir/provenance.txt"

# Select the generic byte API and its reachable dependencies from the crate.
if ! "$charon" rustc --preset=aeneas --sysroot=default --error-on-warnings \
    --start-from crate::Tower::new --start-from crate::Tower::apply \
    --start-from crate::Tower::operation_counts --dest-file "$output_dir/field_tower.llbc" \
    -- src/lib.rs --crate-name=field_tower --crate-type=lib --edition=2024 \
    --target=x86_64-unknown-linux-gnu -C overflow-checks=yes --out-dir "$output_dir/rust" \
    >"$output_dir/charon.log" 2>&1; then
    cat "$output_dir/charon.log" >&2
    exit 1
fi

# Recursive loop definitions let Lean check mutual recursion between loop bodies and add_product.
if ! "$aeneas" -backend lean -namespace FieldTower -dest "$output_dir" -no-progress-bar \
    -loops-to-rec -warnings-as-errors -emit-json "$output_dir/field_tower.llbc" \
    >"$output_dir/aeneas.log" 2>&1; then
    cat "$output_dir/aeneas.log" >&2
    exit 1
fi

model="$output_dir/FieldTower.lean"
if ! grep -qx 'namespace FieldTower' "$model"; then
    printf '%s\n' 'The generated model is missing the FieldTower namespace.' >&2
    exit 1
fi
for method in new decode encode level operation_counts apply mul add_product; do
    if ! grep -qE "^def Tower\\.$method([[:space:]]|$)" "$model"; then
        printf 'The generated model is missing FieldTower.Tower.%s.\n' "$method" >&2
        exit 1
    fi
done
if grep -nE '^[[:space:]]*(axiom|opaque)[[:space:]]|(^|[^[:alnum:]_])(sorry|admit)($|[^[:alnum:]_])' "$model"; then
    printf '%s\n' 'The generated model contains unresolved definitions or proof placeholders.' >&2
    exit 1
fi
printf 'Extracted %s\n' "$model"
