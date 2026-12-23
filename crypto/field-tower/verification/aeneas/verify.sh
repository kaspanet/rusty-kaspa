#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
tool_home=${AENEAS_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/kaspa-field-tower/aeneas-6aaefc2}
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
    "$lean" -DwarningAsError=true -o "$build_dir/olean/FieldTower.olean" FieldTower.lean
)
(
    cd -- "$script_dir/.."
    for module in TowerLaws TowerShape TowerBlocks TowerSparse TowerDescriptor TowerModel TowerExamples TowerQuotient TowerEncoding \
        TowerConvolution TowerRemainder TowerReduction TowerElements TowerProduct TowerShortcuts TowerNormalForm \
        TowerExtensionSpec TowerOperators TowerRecurrence TowerExtension TowerUnique; do
        "$lean" -DwarningAsError=true -o "$build_dir/olean/$module.olean" "$module.lean"
    done
)
cd -- "$build_dir"
for module in Proofs Mod17 QuadraticLoop Quadratic QuadraticWitness; do
    cp -- "$script_dir/$module.lean" "$module.lean"
    "$lean" -DwarningAsError=true -o "$build_dir/olean/$module.olean" "$module.lean"
done

cat >Audit.lean <<'LEAN'
import Proofs
import QuadraticWitness
import Lean

open Lean Elab Command

run_cmd do
  let env ← getEnv
  let some modelId := env.getModuleIdx? `FieldTower
    | throwError "Missing FieldTower module"
  let some mod17Id := env.getModuleIdx? `Mod17
    | throwError "Missing Mod17 module"
  let kernel := `FieldTower.Tower.add_product
  unless env.getModuleIdxFor? kernel == some modelId && env.hasExposedBody kernel do
    throwError "Missing body for FieldTower.Tower.add_product"
  let permitted := #[`propext, `Classical.choice, `Quot.sound]
  let proofs := #[
    (`Proofs, `FieldTowerVerification.reduction_index_spec),
    (`Proofs, `FieldTowerVerification.add_mul_default_spec),
    (`Proofs, `FieldTowerVerification.add_product_base_spec),
    (`Proofs, `FieldTowerVerification.add_product_base_matches_tower),
    (`QuadraticLoop, `FieldTowerVerification.add_product_loop0_spec),
    (`Quadratic, `FieldTowerVerification.add_product_quadratic_matches_tower),
    (`QuadraticWitness, `FieldTowerVerification.add_product_mod17_quadratic_matches_tower)]
  let mut auditedModules := #[modelId, mod17Id]
  for (moduleName, proof) in proofs do
    let some moduleId := env.getModuleIdx? moduleName
      | throwError m!"Missing module {moduleName}"
    unless env.getModuleIdxFor? proof == some moduleId do
      throwError m!"Missing theorem {proof} from {moduleName}"
    let some (.thmInfo _) := env.find? proof | throwError m!"Expected theorem {proof}"
    auditedModules := auditedModules.push moduleId
  for (decl, info) in env.constants do
    if (env.getModuleIdxFor? decl).any auditedModules.contains then
      if let .axiomInfo _ := info then
        throwError m!"Unexpected axiom declaration {decl}"
  for decl in (proofs.map Prod.snd).push kernel do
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
