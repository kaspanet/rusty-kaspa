#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

# Use the extracted iterator implementation, before the explicit-loop rewrite.
baseline=59f4be37e237abba2cb4adf9c627c1003b469d96
tmp=$(mktemp -d)
cleanup() {
    rm -f -- "$tmp"/{original.rs,liboriginal.rlib,libconcrete.rlib,compare}
    rmdir -- "$tmp"
}
trap cleanup EXIT
git show "$baseline:crypto/field-math/src/lib.rs" > "$tmp/original.rs"
flags=(--edition 2024 -C opt-level=3 -C overflow-checks=yes -D warnings)
rustc "${flags[@]}" --crate-type rlib --crate-name original "$tmp/original.rs" -o "$tmp/liboriginal.rlib"
rustc "${flags[@]}" --crate-type rlib --crate-name concrete src/lib.rs -o "$tmp/libconcrete.rlib"
rustc "${flags[@]}" verification/compare.rs --extern original="$tmp/liboriginal.rlib" \
    --extern concrete="$tmp/libconcrete.rlib" -o "$tmp/compare"
"$tmp/compare"
