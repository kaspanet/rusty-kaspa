#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 ]]; then
    printf '%s\n' 'Usage: extract.sh NEW_OUTPUT_DIRECTORY' >&2
    exit 2
fi

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
crate_dir=$(cd -- "$script_dir/../.." && pwd -P)
source "$script_dir/ruint-archives.sh"
check_ruint_lock "$crate_dir/../../Cargo.lock"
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
target=x86_64-unknown-linux-gnu

if ! check_ruint_archives "$tool_home/archives"; then
    printf 'Pinned registry archives are required. Run %s/setup.sh first.\n' "$script_dir" >&2
    exit 1
fi

mkdir -- "$1"
output_dir=$(cd -- "$1" && pwd -P)
rust_dir="$output_dir/rust"
model_dir="$output_dir/FieldTower"
mkdir -- "$rust_dir" "$model_dir"

# Rebuild the dependency artifacts from verified archives with the pinned
# compiler. ruint uses the allocation API with crate defaults disabled.
tar --extract --file "$tool_home/archives/ruint-macro-$ruint_macro_version.crate" \
    --directory "$rust_dir" --no-same-owner
tar --extract --file "$tool_home/archives/ruint-$ruint_version.crate" \
    --directory "$rust_dir" --no-same-owner
if ! rustup run "$rust_toolchain" rustc "$rust_dir/ruint-macro-$ruint_macro_version/src/lib.rs" \
    --edition 2021 --crate-name ruint_macro --crate-type proc-macro --extern proc_macro \
    --target "$target" -C overflow-checks=yes -o "$rust_dir/libruint_macro.so" \
    >"$output_dir/ruint-macro.log" 2>&1; then
    cat "$output_dir/ruint-macro.log" >&2
    exit 1
fi
if ! rustup run "$rust_toolchain" rustc "$rust_dir/ruint-$ruint_version/src/lib.rs" \
    --edition 2024 --crate-name ruint --crate-type rlib --cfg 'feature="alloc"' \
    --extern "ruint_macro=$rust_dir/libruint_macro.so" --target "$target" -C overflow-checks=yes \
    -o "$rust_dir/libruint.rlib" >"$output_dir/ruint.log" 2>&1; then
    cat "$output_dir/ruint.log" >&2
    exit 1
fi
cd -- "$crate_dir"
{
    printf 'Charon %s\n%s\n%s\n' "$charon_version" "$aeneas_version" "$rustc_version"
    printf 'Target %s, overflow checks enabled, residues feature enabled\n' "$target"
    sha256sum src/lib.rs src/coefficients.rs src/residues.rs \
        "$tool_home/archives/ruint-$ruint_version.crate" "$tool_home/archives/ruint-macro-$ruint_macro_version.crate"
} >"$output_dir/provenance.txt"

# Select the byte APIs and the production coefficient adapters. The external
# ruint definitions are modeled separately from the generated adapter bodies.
if ! "$charon" rustc --preset=aeneas --sysroot=default --error-on-warnings \
    --start-from crate::Tower::new --start-from crate::Tower::apply \
    --start-from crate::Tower::operation_counts --start-from crate::coefficients \
    --start-from crate::residues::ResidueTower::define --start-from crate::residues::ResidueTower::apply \
    --start-from crate::residues::ResidueTower::operation_counts --opaque ruint \
    --dest-file "$output_dir/field_tower.llbc" \
    -- src/lib.rs --crate-name=field_tower --crate-type=lib --edition=2024 \
    --target "$target" -C overflow-checks=yes --cfg 'feature="residues"' \
    --extern "ruint=$rust_dir/libruint.rlib" -L "dependency=$rust_dir" --out-dir "$rust_dir" \
    >"$output_dir/charon.log" 2>&1; then
    cat "$output_dir/charon.log" >&2
    exit 1
fi

# Keep the generated Rust translation distinct from the numerical library model.
if ! "$aeneas" -backend lean -namespace FieldTower -dest "$model_dir" -no-progress-bar \
    -loops-to-rec -all-computable -split-files -warnings-as-errors -emit-json "$output_dir/field_tower.llbc" \
    >"$output_dir/aeneas.log" 2>&1; then
    cat "$output_dir/aeneas.log" >&2
    exit 1
fi

if ! grep -qx 'namespace FieldTower' "$model_dir/Types.lean" ||
   ! grep -qx 'namespace FieldTower' "$model_dir/Funs.lean"; then
    printf '%s\n' 'The generated modules are missing the FieldTower namespace.' >&2
    exit 1
fi

require_definition() {
    local module=$1 declaration=$2
    if ! awk -v name="$declaration" '
        $2 == name && ($1 == "def" || $1 == "impl_def") { found = 1 }
        END { exit !found }
    ' "$module"; then
        printf 'The generated model is missing the definition of FieldTower.%s.\n' "$declaration" >&2
        exit 1
    fi
}
for method in new sparse_terms decode encode level operation_counts apply apply_decoded \
    add_sub scale zero_fill mul coefficient add_product add_product_generic; do
    require_definition "$model_dir/Funs.lean" "Tower.$method"
done
for declaration in reduction_index saturating_width saturating_products Base.add_mul.default; do
    require_definition "$model_dir/Funs.lean" "$declaration"
done
for method in define apply operation_counts; do
    require_definition "$model_dir/Funs.lean" "residues.ResidueTower.$method"
done
for backend in U64 Uint; do
    backend_path="coefficients.Residues$backend"
    instance="$backend_path.Insts.Field_towerBase$backend"
    require_definition "$model_dir/Funs.lean" "$backend_path.new"
    require_definition "$model_dir/Funs.lean" "$instance"
    for method in width decode encode zero add sub mul; do
        require_definition "$model_dir/Funs.lean" "$instance.$method"
    done
done
require_definition "$model_dir/Funs.lean" 'coefficients.ResiduesU64.Insts.Field_towerBaseU64.add_mul'

rm -- "$model_dir/TypesExternal_Template.lean" "$model_dir/FunsExternal_Template.lean"
cp -- "$script_dir/FieldTower/TypesExternal.lean" "$script_dir/FieldTower/FunsExternal.lean" "$model_dir/"
printf 'module\npublic import FieldTower.Funs\n' >"$output_dir/FieldTower.lean"

for module in "$output_dir/FieldTower.lean" "$model_dir"/*.lean; do
    if grep -nE '^[[:space:]]*(axiom|opaque)[[:space:]]|(^|[^[:alnum:]_])(sorry|sorryAx|admit)($|[^[:alnum:]_])' "$module"; then
        printf 'Unresolved definitions or proof placeholders in %s.\n' "$module" >&2
        exit 1
    fi
done
printf 'Extracted %s\n' "$output_dir/FieldTower.lean"
