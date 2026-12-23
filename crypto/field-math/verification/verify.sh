#!/usr/bin/env bash
set -euo pipefail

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

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if [[ $(cargo anneal --version) != 'cargo-anneal 0.2.0-alpha.19' ]]; then
    printf '%s\n' 'cargo-anneal 0.2.0-alpha.19 is required.' >&2
    exit 1
fi

"$lean_cmd" -DwarningAsError=true verification/TowerLaws.lean
cargo anneal verify --request verification/index/request.json
printf '%s\n' 'Verified the Lean tower laws and the selected Rust reduction_index helper with runtime overflow checks off.'
