#!/usr/bin/env bash
set -euo pipefail

lean_only=false
if [[ $# == 1 && $1 == --lean-only ]]; then
    lean_only=true
elif [[ $# != 0 ]]; then
    printf '%s\n' 'Usage: verify.sh [--lean-only]' >&2
    exit 2
fi

export ELAN_TOOLCHAIN=leanprover/lean4:v4.35.0

lean_cmd=$(command -v "${LEAN:-lean}") || {
    printf '%s\n' 'Lean 4.35.0 is required. Set LEAN to its executable or add it to PATH.' >&2
    exit 1
}
[[ $lean_cmd == /* ]] || lean_cmd=$PWD/$lean_cmd
lean_version=$("$lean_cmd" --version)
if [[ $lean_version != 'Lean (version 4.35.0,'* ]]; then
    printf 'Expected Lean 4.35.0. Found %s\n' "$lean_version" >&2
    exit 1
fi

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
build_dir=$(mktemp -d)
trap 'rm -rf -- "$build_dir"' EXIT
for module in TowerSpec TowerLaws TowerShape TowerBlocks TowerSparse TowerDescriptor TowerModel TowerQuotient TowerEncoding \
    TowerConvolution TowerRemainder TowerReduction TowerElements TowerSubtraction TowerProduct TowerShortcuts TowerNormalForm \
    TowerExtensionSpec TowerOperators TowerRecurrence TowerExtension TowerUnique TowerExamples TowerTheorems TowerAdditionalTheorems; do
    LEAN_PATH="$build_dir" "$lean_cmd" -DwarningAsError=true -o "$build_dir/$module.olean" "$module.lean"
done
printf '%s\n' 'Verified the Lean tower laws and specification.'

if [[ $lean_only == true ]]; then
    exit 0
fi

cd ..
if [[ $(cargo anneal --version) != 'cargo-anneal 0.2.0-alpha.19' ]]; then
    printf '%s\n' 'cargo-anneal 0.2.0-alpha.19 is required.' >&2
    exit 1
fi

cargo anneal verify --request verification/index/request.json
printf '%s\n' 'Verified the selected Rust reduction_index helper with runtime overflow checks off.'
