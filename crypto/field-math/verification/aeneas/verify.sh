#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
tool_home=${AENEAS_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/kaspa-field-math/aeneas-6aaefc2}
if [[ ! -x $tool_home/lean-4.36.0-linux/bin/lean || ! -s $tool_home/leanpath ]]; then
    printf 'Pinned Lean and Aeneas libraries are required. Run %s/setup.sh first.\n' "$script_dir" >&2
    exit 1
fi
tool_home=$(cd -- "$tool_home" && pwd -P)
lean="$tool_home/lean-4.36.0-linux/bin/lean"
lean_version=$("$lean" --version)
if [[ $lean_version != 'Lean (version 4.36.0,'* ]]; then
    printf 'Expected Lean 4.36.0. Found %s\n' "$lean_version" >&2
    exit 1
fi

build_dir=$(mktemp -d)
trap 'rm -rf -- "$build_dir"' EXIT
mkdir -- "$build_dir/olean"
unset LEAN_SYSROOT LEAN_SRC_PATH
export LEAN_PATH="$build_dir/olean:$(<"$tool_home/leanpath")"

"$script_dir/extract.sh" "$build_dir/model"
(
    cd -- "$build_dir/model"
    "$lean" -DwarningAsError=true -o "$build_dir/olean/FieldMath.olean" FieldMath.lean
)
(
    cd -- "$script_dir/.."
    for module in TowerLaws TowerShape TowerBlocks TowerSparse TowerDescriptor TowerModel TowerExamples TowerQuotient TowerEncoding \
        TowerConvolution TowerRemainder TowerReduction TowerElements TowerProduct TowerShortcuts TowerNormalForm \
        TowerExtensionSpec TowerOperators TowerRecurrence TowerExtension TowerUnique; do
        "$lean" -DwarningAsError=true -o "$build_dir/olean/$module.olean" "$module.lean"
    done
)
cp -- "$script_dir/Proofs.lean" "$build_dir/Proofs.lean"
cd -- "$build_dir"
"$lean" -DwarningAsError=true -o "$build_dir/olean/Proofs.olean" Proofs.lean

cat >Audit.lean <<'LEAN'
import Proofs
import Lean

open Lean Elab Command

run_cmd do
  let env ← getEnv
  let some modelId := env.getModuleIdx? `FieldMath
    | throwError "Missing FieldMath module"
  let some proofsId := env.getModuleIdx? `Proofs
    | throwError "Missing Proofs module"
  let kernel := `FieldMath.Tower.mul_into
  unless env.getModuleIdxFor? kernel == some modelId && env.hasExposedBody kernel do
    throwError "Missing body for FieldMath.Tower.mul_into"
  let permitted := #[`propext, `Classical.choice, `Quot.sound]
  let proofs := #[
    `FieldMathVerification.reduction_index_spec, `FieldMathVerification.mul_into_base_spec,
    `FieldMathVerification.mul_into_base_matches_tower]
  for proof in proofs do
    unless env.getModuleIdxFor? proof == some proofsId do
      throwError m!"Missing theorem {proof} from Proofs"
    let some (.thmInfo _) := env.find? proof | throwError m!"Expected theorem {proof}"
  for (decl, info) in env.constants do
    let source := env.getModuleIdxFor? decl
    if source == some modelId || source == some proofsId then
      if let .axiomInfo _ := info then
        throwError m!"Unexpected axiom declaration {decl}"
  for decl in proofs.push kernel do
    let axioms ← collectAxioms decl
    for ax in axioms do
      unless permitted.contains ax do
        throwError m!"{decl} depends on unexpected axiom {ax}"
    logInfo m!"{decl} axioms {axioms}"
LEAN
# This audit checks the named proof entry points and the generated routine.
"$lean" -DwarningAsError=true Audit.lean

printf '%s\n' 'Evaluating generated quadratic and cubic examples.'
cp -- "$script_dir/Examples.lean" Examples.lean
"$lean" -DwarningAsError=true Examples.lean
