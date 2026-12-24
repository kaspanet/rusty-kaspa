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
mkdir -p -- "$build_dir/olean/FieldTower"
unset LEAN_SYSROOT LEAN_SRC_PATH
export LEAN_PATH="$build_dir/olean:$(<"$tool_home/leanpath")"

lean_check() {
    # The dispatcher includes modeled integers as wide as 4096 bits.
    "$lean" -DwarningAsError=true -Dexponentiation.threshold=4096 "$@"
}

"$script_dir/extract.sh" "$build_dir/model"
"$script_dir/extract-limbs.sh" "$build_dir/limbs"
(
    cd -- "$build_dir/limbs"
    lean_check -o "$build_dir/olean/Muladd.olean" Muladd.lean
)
model_parts=(TypesExternal Types FunsExternal Funs)
(
    cd -- "$build_dir/model"
    for module in "${model_parts[@]}"; do
        lean_check -o "$build_dir/olean/FieldTower/$module.olean" "FieldTower/$module.lean"
    done
    lean_check -o "$build_dir/olean/FieldTower.olean" FieldTower.lean
)
tower_modules=(
    TowerSpec TowerLaws TowerShape TowerBlocks TowerSparse TowerDescriptor TowerModel TowerQuotient TowerEncoding
    TowerConvolution TowerRemainder TowerReduction TowerElements TowerSubtraction TowerProduct TowerShortcuts TowerNormalForm
    TowerExtensionSpec TowerOperators TowerRecurrence TowerExtension TowerUnique TowerExamples TowerTheorems TowerAdditionalTheorems
)
(
    cd -- "$script_dir/.."
    for module in "${tower_modules[@]}"; do
        lean_check -o "$build_dir/olean/$module.olean" "$module.lean"
    done
)
cd -- "$build_dir"
modules=(
    BaseSpec CanonicalLaws CoefficientValidity Proofs Mod17 QuadraticLoop Quadratic QuadraticWitness BaseWitness
    CodecSpec VectorProofs CodecProofs CodecRefinement CodecResidue CodecWitness CodecTheorems Modulus ModulusProof
    DescriptorSpec DescriptorSparse LevelProof TowerLevels DescriptorProof DescriptorTheorems
    AddSubProof ScaleProof ApplySpec PublicSpec PublicMath ApplyChecks
    LimbProofs LimbSub LimbDecode LimbTheorems
    MontgomerySpec MontgomeryProofs MontgomeryBackend MontgomeryTheorems
    MulBounds MulLoopSpec MulBuffers MulConvolution MulReduction MulGeneric
    MulEvaluation MulSparseMath MulConvolutionMath MulReductionMath MulModel MulCorrect
    MixedProduct MulBlocks MulWrapper ApplyArithmetic PublicProof EndToEnd PublicTheorems MontgomeryPublic
    NativeArithmetic NativeCodec NativeBackend WideArithmetic WideCodec
    ResidueSpec ResidueDefine ResidueApply ResidueEndToEnd ResidueTheorems
)
for module in "${modules[@]}"; do
    cp -- "$script_dir/$module.lean" "$module.lean"
    lean_check -o "$build_dir/olean/$module.olean" "$module.lean"
done

printf '%s\n' 'Evaluating generated multiplication and byte API examples.'
cp -- "$script_dir/Examples.lean" Examples.lean
lean_check -o "$build_dir/olean/Examples.olean" Examples.lean

# Audit every checked module, including generated and external definitions.
model_modules=(FieldTower)
for module in "${model_parts[@]}"; do
    model_modules+=("FieldTower.$module")
done
checked_modules=("${model_modules[@]}" Muladd "${tower_modules[@]}" "${modules[@]}" Examples)
printf 'import %s\n' "${checked_modules[@]}" >Audit.lean
printf '%s\n' "${checked_modules[@]}" >modules.txt
cat >>Audit.lean <<'LEAN'
import Lean

open Lean Elab Command

run_cmd do
  let env ← getEnv
  let some modelId := env.getModuleIdx? `FieldTower.Funs
    | throwError "Missing generated FieldTower.Funs module"
  let methods := #[`FieldTower.Tower.new, `FieldTower.Tower.decode, `FieldTower.Tower.encode,
    `FieldTower.Tower.level, `FieldTower.Tower.operation_counts,
    `FieldTower.Tower.apply, `FieldTower.Tower.apply_decoded,
    `FieldTower.Tower.mul, `FieldTower.Tower.add_product, `FieldTower.Tower.add_product_generic,
    `FieldTower.Tower.scale, `FieldTower.Tower.add_sub, `FieldTower.Tower.coefficient,
    `FieldTower.Tower.zero_fill, `FieldTower.Tower.sparse_terms, `FieldTower.Base.add_mul.default,
    `FieldTower.coefficients.valid_modulus, `FieldTower.coefficients.word,
    `FieldTower.coefficients.ResiduesU64.new, `FieldTower.coefficients.ResiduesUint.new,
    `FieldTower.residues.ResidueTower.define, `FieldTower.residues.ResidueTower.apply,
    `FieldTower.residues.ResidueTower.operation_counts]
  let mut methods := methods
  for backend in ["U64", "Uint"] do
    let adapter := s!"FieldTower.coefficients.Residues{backend}.Insts.Field_towerBase{backend}"
    methods := methods.push adapter.toName
    for method in ["width", "decode", "encode", "zero", "add", "sub", "mul"] do
      methods := methods.push (s!"{adapter}.{method}").toName
  methods := methods.push `FieldTower.coefficients.ResiduesU64.Insts.Field_towerBaseU64.add_mul
  for method in methods do
    unless env.getModuleIdxFor? method == some modelId && env.hasExposedBody method do
      throwError m!"Missing generated body {method}"
  let some limbId := env.getModuleIdx? `Muladd
    | throwError "Missing crypto-bigint translation"
  let limbs := #[`Reduction.uint.modular.reduction.muladdcarry, `Reduction.limb.add.Limb.adc,
    `Reduction.limb.mul.Limb.mac, `Reduction.limb.sub.Limb.sbb, `Reduction.uint.encoding.Uint.from_le_slice]
  for method in limbs do
    unless env.getModuleIdxFor? method == some limbId && env.hasExposedBody method do
      throwError m!"Missing generated limb function {method}"
  let permitted := #[`propext, `Classical.choice, `Quot.sound]
  let proofs := #[
    (`Proofs, `FieldTowerVerification.reduction_index_spec),
    (`Proofs, `FieldTowerVerification.add_mul_default_spec),
    (`Proofs, `FieldTowerVerification.add_product_base_spec),
    (`Proofs, `FieldTowerVerification.add_product_base_matches_tower),
    (`QuadraticLoop, `FieldTowerVerification.add_product_loop0_spec),
    (`Quadratic, `FieldTowerVerification.add_product_quadratic_matches_tower),
    (`QuadraticWitness, `FieldTowerVerification.add_product_mod17_quadratic_matches_tower),
    (`CodecRefinement, `FieldTowerVerification.decode_after_encode),
    (`CodecRefinement, `FieldTowerVerification.encode_after_decode),
    (`DescriptorProof, `FieldTowerVerification.new_matches_spec),
    (`TowerLevels, `FieldTowerVerification.level_matches_tower_prefix),
    (`TowerLevels, `FieldTowerVerification.operation_counts_matches_prefix),
    (`MulCorrect, `FieldTowerVerification.add_product_matches_tower),
    (`PublicMath, `FieldTowerVerification.exact_coefficients),
    (`PublicProof, `FieldTowerVerification.new_apply_error),
    (`MulWrapper, `FieldTowerVerification.mul_matches_tower),
    (`PublicProof, `FieldTowerVerification.apply_matches_tower),
    (`EndToEnd, `FieldTowerVerification.new_apply_matches),
    (`EndToEnd, `FieldTowerVerification.new_apply_script_size),
    (`EndToEnd, `FieldTowerVerification.mod17_new_apply),
    (`ModulusProof, `FieldTowerVerification.modulus_accepted_iff),
    (`ModulusProof, `FieldTowerVerification.valid_modulus_spec),
    (`NativeArithmetic, `FieldTowerVerification.Native.zero_spec),
    (`NativeArithmetic, `FieldTowerVerification.Native.add_spec),
    (`NativeArithmetic, `FieldTowerVerification.Native.sub_spec),
    (`NativeArithmetic, `FieldTowerVerification.Native.mul_spec),
    (`NativeArithmetic, `FieldTowerVerification.Native.add_mul_spec),
    (`NativeCodec, `FieldTowerVerification.Native.new_spec),
    (`NativeCodec, `FieldTowerVerification.Native.decode_spec),
    (`NativeCodec, `FieldTowerVerification.Native.encode_spec),
    (`NativeBackend, `FieldTowerVerification.Native.arithmetic_laws),
    (`NativeBackend, `FieldTowerVerification.Native.codec_laws),
    (`WideArithmetic, `FieldTowerVerification.Wide.zero_spec),
    (`WideArithmetic, `FieldTowerVerification.Wide.add_spec),
    (`WideArithmetic, `FieldTowerVerification.Wide.sub_spec),
    (`WideArithmetic, `FieldTowerVerification.Wide.mul_spec),
    (`WideArithmetic, `FieldTowerVerification.Wide.add_mul_spec),
    (`WideArithmetic, `FieldTowerVerification.Wide.arithmetic_laws),
    (`WideCodec, `FieldTowerVerification.Wide.new_spec),
    (`WideCodec, `FieldTowerVerification.Wide.decode_spec),
    (`WideCodec, `FieldTowerVerification.Wide.encode_spec),
    (`WideCodec, `FieldTowerVerification.Wide.codec_laws),
    (`ResidueDefine, `FieldTowerVerification.residue_define_matches),
    (`ResidueApply, `FieldTowerVerification.residue_apply_matches),
    (`ResidueApply, `FieldTowerVerification.residue_counts_matches),
    (`ResidueEndToEnd, `FieldTowerVerification.residue_new_apply),
    (`LimbProofs, `FieldTowerVerification.muladdcarry_spec),
    (`LimbProofs, `FieldTowerVerification.limb_adc_spec),
    (`LimbProofs, `FieldTowerVerification.limb_mac_spec),
    (`LimbSub, `FieldTowerVerification.limb_sbb_spec),
    (`LimbDecode, `FieldTowerVerification.uint_from_le_slice_spec),
    (`MontgomeryProofs, `FieldTowerVerification.Montgomery.reduce_spec),
    (`MontgomeryBackend, `FieldTowerVerification.Montgomery.read_padded_montgomery),
    (`MontgomeryBackend, `FieldTowerVerification.Montgomery.model_arithmetic_laws),
    (`MontgomeryBackend, `FieldTowerVerification.Montgomery.model_codec_laws),
    (`MontgomeryPublic, `FieldTowerVerification.Montgomery.model_new_apply),
    (`MontgomeryPublic, `FieldTowerVerification.Montgomery.model_new_apply_script_size)]
  for (moduleName, proof) in proofs do
    let some moduleId := env.getModuleIdx? moduleName
      | throwError m!"Missing module {moduleName}"
    unless env.getModuleIdxFor? proof == some moduleId do
      throwError m!"Missing theorem {proof} from {moduleName}"
    let some (.thmInfo _) := env.find? proof | throwError m!"Expected theorem {proof}"
  let mut auditedModules := #[]
  for modStr in (← IO.FS.readFile "modules.txt").splitOn "\n" do
    if !modStr.isEmpty then
      let some moduleId := env.getModuleIdx? modStr.toName | throwError m!"Missing module {modStr}"
      auditedModules := auditedModules.push moduleId
  for (decl, info) in env.constants do
    if (env.getModuleIdxFor? decl).any auditedModules.contains then
      if let .axiomInfo _ := info then
        throwError m!"Unexpected axiom declaration {decl}"
      if info.type.hasSorry || (info.value? (allowOpaque := true)).any Expr.hasSorry then
        throwError m!"Unresolved proof in {decl}"
  for decl in methods ++ limbs ++ proofs.map Prod.snd do
    let axioms ← collectAxioms decl
    for ax in axioms do
      unless permitted.contains ax do
        throwError m!"{decl} depends on unexpected axiom {ax}"
    logInfo m!"{decl} axioms {axioms}"
LEAN
lean_check Audit.lean
