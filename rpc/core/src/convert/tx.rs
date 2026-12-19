//! Conversion of Transaction related types

use crate::{
    RpcError, RpcOptionalTransaction, RpcOptionalTransactionInput, RpcOptionalTransactionInputVerboseData,
    RpcOptionalTransactionOutput, RpcOptionalTransactionVerboseData, RpcResult, RpcTransaction, RpcTransactionInput,
    RpcTransactionOutput,
};
use kaspa_consensus_core::mass::{ComputeBudget, SigopCount};
use kaspa_consensus_core::tx::{ComputeCommit, SignableTransaction, Transaction, TransactionInput, TransactionOutput};

struct RpcInputWithVersion {
    version: u16,
    input: RpcTransactionInput,
}

fn invalid_input_mass_variant(field: &str, version: u16) -> RpcError {
    RpcError::General(format!("RpcTransactionInput.{field} is inconsistent with transaction version {version}"))
}

impl TryFrom<RpcInputWithVersion> for TransactionInput {
    type Error = RpcError;

    fn try_from(value: RpcInputWithVersion) -> RpcResult<Self> {
        let mass = if ComputeCommit::version_expects_compute_budget_field(value.version) {
            if value.input.sig_op_count != 0 {
                return Err(invalid_input_mass_variant("sig_op_count", value.version));
            }
            ComputeBudget(value.input.compute_budget).into()
        } else {
            if value.input.compute_budget != 0 {
                return Err(invalid_input_mass_variant("compute_budget", value.version));
            }
            SigopCount(value.input.sig_op_count).into()
        };

        Ok(TransactionInput::new_with_mass(
            value.input.previous_outpoint.into(),
            value.input.signature_script,
            value.input.sequence,
            mass,
        ))
    }
}

struct RpcOptionalInputWithVersion {
    version: u16,
    input: RpcOptionalTransactionInput,
}

impl TryFrom<RpcOptionalInputWithVersion> for TransactionInput {
    type Error = RpcError;

    fn try_from(value: RpcOptionalInputWithVersion) -> RpcResult<Self> {
        let previous_outpoint = value
            .input
            .previous_outpoint
            .ok_or(RpcError::MissingRpcFieldError("RpcTransactionInput".to_owned(), "previous_outpoint".to_owned()))?
            .try_into()?;
        let signature_script = value
            .input
            .signature_script
            .ok_or(RpcError::MissingRpcFieldError("RpcTransactionInput".to_owned(), "signature_script".to_owned()))?;
        let sequence =
            value.input.sequence.ok_or(RpcError::MissingRpcFieldError("RpcTransactionInput".to_owned(), "sequence".to_owned()))?;

        let mass = if ComputeCommit::version_expects_compute_budget_field(value.version) {
            if value.input.sig_op_count.is_some_and(|v| v != 0) {
                return Err(invalid_input_mass_variant("sig_op_count", value.version));
            }
            ComputeBudget(value.input.compute_budget.unwrap_or_default()).into()
        } else {
            if value.input.compute_budget.is_some_and(|v| v != 0) {
                return Err(invalid_input_mass_variant("compute_budget", value.version));
            }
            SigopCount(value.input.sig_op_count.unwrap_or_default()).into()
        };

        Ok(TransactionInput::new_with_mass(previous_outpoint, signature_script, sequence, mass))
    }
}

// ----------------------------------------------------------------------------
// consensus_core to rpc_core
// ----------------------------------------------------------------------------

impl From<&Transaction> for RpcTransaction {
    fn from(item: &Transaction) -> Self {
        Self {
            version: item.version,
            inputs: item.inputs.iter().map(RpcTransactionInput::from).collect(),
            outputs: item.outputs.iter().map(RpcTransactionOutput::from).collect(),
            lock_time: item.lock_time,
            subnetwork_id: item.subnetwork_id,
            gas: item.gas,
            payload: item.payload.clone(),
            storage_mass: item.storage_mass(),
            verbose_data: None,
        }
    }
}

impl From<&TransactionOutput> for RpcTransactionOutput {
    fn from(item: &TransactionOutput) -> Self {
        Self {
            value: item.value,
            script_public_key: item.script_public_key.clone(),
            verbose_data: None,
            covenant: item.covenant.map(Into::into),
        }
    }
}

impl From<&TransactionInput> for RpcTransactionInput {
    fn from(item: &TransactionInput) -> Self {
        Self {
            previous_outpoint: item.previous_outpoint.into(),
            signature_script: item.signature_script.clone(),
            sequence: item.sequence,
            sig_op_count: item.compute_commit.sig_op_count().unwrap_or(0),
            compute_budget: item.compute_commit.compute_budget().unwrap_or(0),
            verbose_data: None,
        }
    }
}

// ----------------------------------------------------------------------------
// rpc_core to consensus_core
// ----------------------------------------------------------------------------

impl TryFrom<RpcTransaction> for Transaction {
    type Error = RpcError;
    fn try_from(item: RpcTransaction) -> RpcResult<Self> {
        let version = item.version;
        let transaction = Transaction::new(
            version,
            item.inputs
                .into_iter()
                .map(|input| RpcInputWithVersion { version, input }.try_into())
                .collect::<RpcResult<Vec<kaspa_consensus_core::tx::TransactionInput>>>()?,
            item.outputs
                .into_iter()
                .map(|output| {
                    if version == 0 && output.covenant.is_some() {
                        return Err(RpcError::General(
                            "RpcTransactionOutput.covenant is not allowed in transaction version 0".to_owned(),
                        ));
                    }
                    TransactionOutput::try_from(output)
                })
                .collect::<RpcResult<Vec<kaspa_consensus_core::tx::TransactionOutput>>>()?,
            item.lock_time,
            item.subnetwork_id,
            item.gas,
            item.payload.clone(),
        );
        transaction.set_storage_mass(item.storage_mass);
        Ok(transaction)
    }
}

impl TryFrom<RpcTransactionOutput> for TransactionOutput {
    type Error = RpcError;
    fn try_from(item: RpcTransactionOutput) -> RpcResult<Self> {
        Ok(Self::with_covenant(item.value, item.script_public_key, item.covenant.map(Into::into)))
    }
}

// ----------------------------------------------------------------------------
// consensus_core to optional rpc_core
// ----------------------------------------------------------------------------

impl From<&Transaction> for RpcOptionalTransaction {
    fn from(item: &Transaction) -> Self {
        Self {
            version: Some(item.version),
            inputs: item.inputs.iter().map(RpcOptionalTransactionInput::from).collect(),
            outputs: item.outputs.iter().map(RpcOptionalTransactionOutput::from).collect(),
            lock_time: Some(item.lock_time),
            subnetwork_id: Some(item.subnetwork_id),
            gas: Some(item.gas),
            payload: Some(item.payload.clone()),
            storage_mass: Some(item.storage_mass()),
            verbose_data: None,
        }
    }
}

impl From<&SignableTransaction> for RpcOptionalTransaction {
    fn from(item: &SignableTransaction) -> Self {
        let mut transaction = Self::from(&item.tx);
        for (input, entry) in transaction.inputs.iter_mut().zip(&item.entries) {
            input.verbose_data = Some(RpcOptionalTransactionInputVerboseData { utxo_entry: entry.clone().map(Into::into) });
        }
        transaction.verbose_data = Some(RpcOptionalTransactionVerboseData {
            transaction_id: Some(item.id()),
            hash: Some(kaspa_consensus_core::hashing::tx::hash(&item.tx)),
            compute_mass: item.calculated_non_contextual_masses.map(|masses| masses.compute_mass),
            block_hash: None,
            block_time: None,
        });
        transaction
    }
}

impl From<&TransactionOutput> for RpcOptionalTransactionOutput {
    fn from(item: &TransactionOutput) -> Self {
        Self {
            value: Some(item.value),
            script_public_key: Some(item.script_public_key.clone()),
            verbose_data: None,
            covenant: item.covenant.map(Into::into),
        }
    }
}

impl From<&TransactionInput> for RpcOptionalTransactionInput {
    fn from(item: &TransactionInput) -> Self {
        Self {
            previous_outpoint: Some(item.previous_outpoint.into()),
            signature_script: Some(item.signature_script.clone()),
            sequence: Some(item.sequence),
            sig_op_count: Some(item.compute_commit.sig_op_count().unwrap_or(0)),
            compute_budget: Some(item.compute_commit.compute_budget().unwrap_or(0)),
            verbose_data: None,
        }
    }
}

// ----------------------------------------------------------------------------
// optional rpc_core to consensus_core
// ----------------------------------------------------------------------------

impl TryFrom<RpcOptionalTransaction> for Transaction {
    type Error = RpcError;
    fn try_from(item: RpcOptionalTransaction) -> RpcResult<Self> {
        let version = item.version.ok_or(RpcError::MissingRpcFieldError("RpcTransaction".to_owned(), "version".to_owned()))?;
        let transaction = Transaction::new(
            version,
            item.inputs
                .into_iter()
                .map(|input| RpcOptionalInputWithVersion { version, input }.try_into())
                .collect::<RpcResult<Vec<kaspa_consensus_core::tx::TransactionInput>>>()?,
            item.outputs
                .into_iter()
                .map(|output| {
                    if version == 0 && output.covenant.as_ref().is_some_and(|binding| binding.0.is_some()) {
                        return Err(RpcError::General(
                            "RpcOptionalTransactionOutput.covenant is not allowed in transaction version 0".to_owned(),
                        ));
                    }
                    TransactionOutput::try_from(output)
                })
                .collect::<RpcResult<Vec<kaspa_consensus_core::tx::TransactionOutput>>>()?,
            item.lock_time.ok_or(RpcError::MissingRpcFieldError("RpcTransaction".to_owned(), "lock_time".to_owned()))?,
            item.subnetwork_id.ok_or(RpcError::MissingRpcFieldError("RpcTransaction".to_owned(), "subnetwork_id".to_owned()))?,
            item.gas.ok_or(RpcError::MissingRpcFieldError("RpcTransaction".to_owned(), "gas".to_owned()))?,
            item.payload.ok_or(RpcError::MissingRpcFieldError("RpcTransaction".to_owned(), "payload".to_owned()))?,
        );
        transaction.set_storage_mass(
            item.storage_mass.ok_or(RpcError::MissingRpcFieldError("RpcTransaction".to_owned(), "storage_mass".to_owned()))?,
        );
        Ok(transaction)
    }
}

impl TryFrom<RpcOptionalTransactionOutput> for TransactionOutput {
    type Error = RpcError;
    fn try_from(item: RpcOptionalTransactionOutput) -> RpcResult<Self> {
        Ok(Self::with_covenant(
            item.value.ok_or(RpcError::MissingRpcFieldError("RpcTransactionOutput".to_owned(), "value".to_owned()))?,
            item.script_public_key
                .ok_or(RpcError::MissingRpcFieldError("RpcTransactionOutput".to_owned(), "script_public_key".to_owned()))?,
            item.covenant.and_then(|bind| bind.0.map(Into::into)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::{
        subnets::SubnetworkId,
        tx::{CovenantBinding, ScriptPublicKey, TransactionOutpoint},
    };
    use kaspa_hashes::Hash;

    #[test]
    fn transaction_conversion_rejects_v0_covenant_and_keeps_v1_covenant() {
        let binding = CovenantBinding::new(0, Hash::from_bytes([7; 32]));
        let input = TransactionInput::new(TransactionOutpoint::new(Hash::from_u64_word(1), 0), vec![], 0, 2);
        let output = TransactionOutput::with_covenant(1000, ScriptPublicKey::default(), Some(binding));
        let tx = Transaction::new(0, vec![input], vec![output], 0, SubnetworkId::default(), 0, vec![]);

        let mut rpc = RpcTransaction::from(&tx);
        assert_eq!(
            Transaction::try_from(rpc.clone()).unwrap_err().to_string(),
            "RpcTransactionOutput.covenant is not allowed in transaction version 0"
        );
        rpc.outputs[0].covenant = None;
        assert!(Transaction::try_from(rpc).unwrap().outputs[0].covenant.is_none());

        let mut optional = RpcOptionalTransaction::from(&tx);
        assert_eq!(
            Transaction::try_from(optional.clone()).unwrap_err().to_string(),
            "RpcOptionalTransactionOutput.covenant is not allowed in transaction version 0"
        );
        optional.outputs[0].covenant.as_mut().unwrap().0 = None;
        assert!(Transaction::try_from(optional.clone()).unwrap().outputs[0].covenant.is_none());
        optional.outputs[0].covenant = None;
        assert!(Transaction::try_from(optional).unwrap().outputs[0].covenant.is_none());

        let mut v1 = tx;
        v1.version = 1;
        v1.inputs[0].compute_commit = ComputeBudget(10).into();
        let rpc_v1 = RpcTransaction::from(&v1);
        assert_eq!(Transaction::try_from(rpc_v1).unwrap().outputs[0].covenant, Some(binding));
        let optional_v1 = RpcOptionalTransaction::from(&v1);
        assert_eq!(Transaction::try_from(optional_v1).unwrap().outputs[0].covenant, Some(binding));
    }

    #[test]
    fn transaction_conversion_rejects_wrong_version_mass_field() {
        let input = TransactionInput::new(TransactionOutpoint::new(Hash::from_u64_word(1), 0), vec![], 0, 2);
        let tx = Transaction::new(0, vec![input], vec![], 0, SubnetworkId::default(), 0, vec![]);

        let mut rpc = RpcTransaction::from(&tx);
        rpc.inputs[0].compute_budget = 123;
        assert!(Transaction::try_from(rpc).is_err());

        let mut optional = RpcOptionalTransaction::from(&tx);
        optional.inputs[0].compute_budget = Some(123);
        assert!(Transaction::try_from(optional).is_err());

        let mut v1 = tx;
        v1.version = 1;
        v1.inputs[0].compute_commit = ComputeBudget(10).into();

        let mut rpc_v1 = RpcTransaction::from(&v1);
        rpc_v1.inputs[0].sig_op_count = 2;
        assert!(Transaction::try_from(rpc_v1).is_err());

        let mut optional_v1 = RpcOptionalTransaction::from(&v1);
        optional_v1.inputs[0].sig_op_count = Some(2);
        assert!(Transaction::try_from(optional_v1).is_err());
    }
}
