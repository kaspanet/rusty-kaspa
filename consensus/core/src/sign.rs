use crate::{
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::{SIG_HASH_ALL, SigHashType},
    },
    mass::{ComputeBudget, SigopCount},
    tx::{ComputeCommit, SignableTransaction, VerifiableTransaction},
};
use itertools::Itertools;
use kaspa_hashes::Hash;
use std::collections::BTreeMap;
use std::iter::once;
use thiserror::Error;

#[derive(Error, Debug, Clone)]
pub enum Error {
    #[error("{0}")]
    Message(String),

    #[error("Secp256k1 -> {0}")]
    Secp256k1Error(#[from] secp256k1::Error),

    #[error("The transaction is partially signed")]
    PartiallySigned,

    #[error("The transaction is fully signed")]
    FullySigned,
}

/// A wrapper enum that represents the transaction signed state. A transaction
/// contained by this enum can be either fully signed or partially signed.
pub enum Signed {
    Fully(SignableTransaction),
    Partially(SignableTransaction),
}

impl Signed {
    /// Returns the transaction if it is fully signed, otherwise returns an error
    pub fn fully_signed(self) -> std::result::Result<SignableTransaction, Error> {
        match self {
            Signed::Fully(tx) => Ok(tx),
            Signed::Partially(_) => Err(Error::PartiallySigned),
        }
    }

    /// Returns the transaction if it is fully signed, otherwise returns the
    /// transaction as an error `Err(tx)`.
    #[allow(clippy::result_large_err)]
    pub fn try_fully_signed(self) -> std::result::Result<SignableTransaction, SignableTransaction> {
        match self {
            Signed::Fully(tx) => Ok(tx),
            Signed::Partially(tx) => Err(tx),
        }
    }

    /// Returns the transaction if it is partially signed, otherwise fail with an error
    pub fn partially_signed(self) -> std::result::Result<SignableTransaction, Error> {
        match self {
            Signed::Fully(_) => Err(Error::FullySigned),
            Signed::Partially(tx) => Ok(tx),
        }
    }

    /// Returns the transaction if it is partially signed, otherwise returns the
    /// transaction as an error `Err(tx)`.
    #[allow(clippy::result_large_err)]
    pub fn try_partially_signed(self) -> std::result::Result<SignableTransaction, SignableTransaction> {
        match self {
            Signed::Fully(tx) => Err(tx),
            Signed::Partially(tx) => Ok(tx),
        }
    }

    /// Returns the transaction regardless of whether it is fully or partially signed
    pub fn unwrap(self) -> SignableTransaction {
        match self {
            Signed::Fully(tx) => tx,
            Signed::Partially(tx) => tx,
        }
    }
}

/// Sign a transaction using schnorr
pub fn sign(mut signable_tx: SignableTransaction, schnorr_key: secp256k1::Keypair) -> SignableTransaction {
    let input_mass = if ComputeCommit::version_expects_compute_budget_field(signable_tx.tx.version) {
        // Assumes grams per sigop = 1000 and 1 compute budget = 100 gram
        ComputeBudget(10).into()
    } else {
        SigopCount(1).into()
    };
    for i in 0..signable_tx.tx.inputs.len() {
        signable_tx.tx.inputs[i].compute_commit = input_mass;
    }

    let reused_values = SigHashReusedValuesUnsync::new();
    for i in 0..signable_tx.tx.inputs.len() {
        let sig_hash = calc_schnorr_signature_hash(&signable_tx.as_verifiable(), i, SIG_HASH_ALL, &reused_values);
        let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice()).unwrap();
        let sig: [u8; 64] = *schnorr_key.sign_schnorr(msg).as_ref();
        // This represents OP_DATA_65 <SIGNATURE+SIGHASH_TYPE> (since signature length is 64 bytes and SIGHASH_TYPE is one byte)
        signable_tx.tx.inputs[i].signature_script = std::iter::once(65u8).chain(sig).chain([SIG_HASH_ALL.to_u8()]).collect();
    }
    signable_tx
}

/// Sign a transaction using schnorr
pub fn sign_with_multiple(mut mutable_tx: SignableTransaction, privkeys: Vec<[u8; 32]>) -> SignableTransaction {
    let mut map = BTreeMap::new();
    for privkey in privkeys {
        let schnorr_key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &privkey).unwrap();
        map.insert(schnorr_key.public_key().serialize(), schnorr_key);
    }

    let input_mass = if ComputeCommit::version_expects_compute_budget_field(mutable_tx.tx.version) {
        // Assumes grams per sigop = 1000 and 1 compute budget = 100 gram
        ComputeBudget(10).into()
    } else {
        SigopCount(1).into()
    };
    for i in 0..mutable_tx.tx.inputs.len() {
        mutable_tx.tx.inputs[i].compute_commit = input_mass;
    }

    let reused_values = SigHashReusedValuesUnsync::new();
    for i in 0..mutable_tx.tx.inputs.len() {
        let script = mutable_tx.entries[i].as_ref().unwrap().script_public_key.script();
        if let Some(schnorr_key) = map.get(script) {
            let sig_hash = calc_schnorr_signature_hash(&mutable_tx.as_verifiable(), i, SIG_HASH_ALL, &reused_values);
            let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice()).unwrap();
            let sig: [u8; 64] = *schnorr_key.sign_schnorr(msg).as_ref();
            // This represents OP_DATA_65 <SIGNATURE+SIGHASH_TYPE> (since signature length is 64 bytes and SIGHASH_TYPE is one byte)
            mutable_tx.tx.inputs[i].signature_script = std::iter::once(65u8).chain(sig).chain([SIG_HASH_ALL.to_u8()]).collect();
        }
    }
    mutable_tx
}

/// TODO (aspect) - merge this with `v1` fn above or refactor wallet core to use the script engine.
/// Sign a transaction using schnorr
#[allow(clippy::result_large_err)]
pub fn sign_with_multiple_v2(mut mutable_tx: SignableTransaction, privkeys: &[[u8; 32]]) -> Signed {
    let mut map = BTreeMap::new();
    for privkey in privkeys {
        let schnorr_key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, privkey).unwrap();
        let schnorr_public_key = schnorr_key.public_key().x_only_public_key().0;
        let script_pub_key_script = once(0x20).chain(schnorr_public_key.serialize()).chain(once(0xac)).collect_vec();
        map.insert(script_pub_key_script, schnorr_key);
    }

    let reused_values = SigHashReusedValuesUnsync::new();
    let mut additional_signatures_required = false;
    for i in 0..mutable_tx.tx.inputs.len() {
        let script = mutable_tx.entries[i].as_ref().unwrap().script_public_key.script();
        if let Some(schnorr_key) = map.get(script) {
            let sig_hash = calc_schnorr_signature_hash(&mutable_tx.as_verifiable(), i, SIG_HASH_ALL, &reused_values);
            let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice()).unwrap();
            let sig: [u8; 64] = *schnorr_key.sign_schnorr(msg).as_ref();
            // This represents OP_DATA_65 <SIGNATURE+SIGHASH_TYPE> (since signature length is 64 bytes and SIGHASH_TYPE is one byte)
            mutable_tx.tx.inputs[i].signature_script = std::iter::once(65u8).chain(sig).chain([SIG_HASH_ALL.to_u8()]).collect();
        } else {
            additional_signatures_required = true;
        }
    }
    if additional_signatures_required { Signed::Partially(mutable_tx) } else { Signed::Fully(mutable_tx) }
}

/// Sign a transaction input with a sighash_type using schnorr
pub fn sign_input(tx: &impl VerifiableTransaction, input_index: usize, private_key: &[u8; 32], hash_type: SigHashType) -> Vec<u8> {
    let reused_values = SigHashReusedValuesUnsync::new();

    let hash = calc_schnorr_signature_hash(tx, input_index, hash_type, &reused_values);
    let msg = secp256k1::Message::from_digest_slice(hash.as_bytes().as_slice()).unwrap();
    let schnorr_key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, private_key).unwrap();
    let sig: [u8; 64] = *schnorr_key.sign_schnorr(msg).as_ref();

    // This represents OP_DATA_65 <SIGNATURE+SIGHASH_TYPE> (since signature length is 64 bytes and SIGHASH_TYPE is one byte)
    std::iter::once(65u8).chain(sig).chain([hash_type.to_u8()]).collect()
}

pub fn verify(tx: &impl VerifiableTransaction) -> Result<(), Error> {
    let reused_values = SigHashReusedValuesUnsync::new();
    for (i, (input, entry)) in tx.populated_inputs().enumerate() {
        if input.signature_script.is_empty() {
            return Err(Error::Message(format!("Signature is empty for input: {i}")));
        }
        let pk = &entry.script_public_key.script()[1..33];
        let pk = secp256k1::XOnlyPublicKey::from_slice(pk)?;
        let sig = secp256k1::schnorr::Signature::from_slice(&input.signature_script[1..65])?;
        let sig_hash = calc_schnorr_signature_hash(tx, i, SIG_HASH_ALL, &reused_values);
        let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice())?;
        sig.verify(&msg, &pk)?;
    }

    Ok(())
}

/// Checks the Schnorr signature of one input of a populated transaction, for an input that spends a Schnorr
/// pay-to-public-key output (`OP_DATA_32 <x-only public key> OP_CHECKSIG`): the input's signature script must be a
/// single 65-byte push of the 64-byte signature followed by its sighash type, and the signature must verify against
/// the public key of the spent output over the transaction's signature hash for that sighash type.
///
/// Returns `Ok(false)` when the signature script is malformed, the sighash type is invalid or the signature does not
/// verify, and an error when the input does not exist or does not spend a Schnorr pay-to-public-key output.
///
/// This does not run the script engine. It is meant for clients that re-check the signatures of transactions they
/// received from a node instead of validating them themselves (for example when replaying a KIP-21 lane).
pub fn verify_input_signature(tx: &impl VerifiableTransaction, input_index: usize) -> Result<bool, Error> {
    if input_index >= tx.tx().inputs.len() {
        return Err(Error::Message(format!("Input index {input_index} is out of range")));
    }
    let (input, entry) = tx.populated_input(input_index);
    let script = entry.script_public_key.script();
    if entry.script_public_key.version() != 0 || script.len() != 34 || script[0] != 32 || script[33] != 0xac {
        return Err(Error::Message(format!("Input {input_index} does not spend a Schnorr pay-to-public-key output")));
    }
    let Ok(public_key) = secp256k1::XOnlyPublicKey::from_slice(&script[1..33]) else { return Ok(false) };
    let signature_script = &input.signature_script;
    if signature_script.len() != 66 || signature_script[0] != 65 {
        return Ok(false);
    }
    let Ok(hash_type) = SigHashType::from_u8(signature_script[65]) else { return Ok(false) };
    let Ok(signature) = secp256k1::schnorr::Signature::from_slice(&signature_script[1..65]) else { return Ok(false) };
    let reused_values = SigHashReusedValuesUnsync::new();
    let sig_hash = calc_schnorr_signature_hash(tx, input_index, hash_type, &reused_values);
    Ok(verify_schnorr_hash(&public_key, &sig_hash, &signature))
}

/// Verifies a Schnorr signature over a 32-byte message hash, such as a transaction signature hash.
pub fn verify_schnorr_hash(public_key: &secp256k1::XOnlyPublicKey, hash: &Hash, signature: &secp256k1::schnorr::Signature) -> bool {
    let msg = secp256k1::Message::from_digest(hash.as_bytes());
    signature.verify(&msg, public_key).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::params::MAINNET_PARAMS,
        mass::{ComputeBudget, GRAMS_PER_COMPUTE_BUDGET_UNIT, SigopCount},
        subnets::SubnetworkId,
        tx::*,
    };
    use secp256k1::{Secp256k1, rand};
    use std::str::FromStr;

    #[test]
    fn test_verify_input_signature() {
        use crate::hashing::sighash_type::{SIG_HASH_ANY_ONE_CAN_PAY, SIG_HASH_NONE, SIG_HASH_SINGLE};

        let secp = Secp256k1::new();
        let (secret_key, public_key) = secp.generate_keypair(&mut rand::thread_rng());
        let (_, other_public_key) = secp.generate_keypair(&mut rand::thread_rng());
        let p2pk = |key: &secp256k1::PublicKey| {
            let mut script = vec![32u8];
            script.extend_from_slice(&key.x_only_public_key().0.serialize());
            script.push(0xac);
            ScriptPublicKey::new(0, ScriptVec::from_slice(&script))
        };
        let prev_tx_id = TransactionId::from_str("880eb9819a31821d9d2399e2f35e2433b72637e393d71ecc9b8d0250f49153c3").unwrap();
        let input = |index| TransactionInput {
            previous_outpoint: TransactionOutpoint { transaction_id: prev_tx_id, index },
            signature_script: vec![],
            sequence: 0,
            compute_commit: ComputeBudget(10).into(),
        };
        let entry = |amount, script_public_key| UtxoEntry {
            amount,
            script_public_key,
            block_daa_score: 0,
            is_coinbase: false,
            covenant_id: None,
        };
        let tx = Transaction::new(
            1,
            vec![input(0), input(1)],
            vec![TransactionOutput { value: 250, script_public_key: p2pk(&public_key), covenant: None }],
            0,
            SubnetworkId::from_bytes([0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            0,
            vec![1, 2, 3],
        );
        let entries = vec![entry(100, p2pk(&public_key)), entry(200, p2pk(&other_public_key))];

        for hash_type in [
            SIG_HASH_ALL,
            SIG_HASH_NONE,
            SIG_HASH_SINGLE,
            SigHashType::from_u8(SIG_HASH_ALL.to_u8() | SIG_HASH_ANY_ONE_CAN_PAY.to_u8()).unwrap(),
        ] {
            let mut signable = SignableTransaction::with_entries(tx.clone(), entries.clone());
            let signature_script = sign_input(&signable.as_verifiable(), 0, &secret_key.secret_bytes(), hash_type);
            signable.tx.inputs[0].signature_script = signature_script;
            // Input 1 carries the same signature, but spends an output of another key
            signable.tx.inputs[1].signature_script = signable.tx.inputs[0].signature_script.clone();
            let verifiable = signable.as_verifiable();
            assert!(verify_input_signature(&verifiable, 0).unwrap(), "{hash_type:?}");
            assert!(!verify_input_signature(&verifiable, 1).unwrap(), "{hash_type:?}");

            // A different payload changes the signature hash
            let mut tampered = signable.clone();
            tampered.tx.payload = vec![1, 2, 4];
            assert!(!verify_input_signature(&tampered.as_verifiable(), 0).unwrap());

            // A changed sighash type byte is checked against its own hash
            let mut retyped = signable.clone();
            let last = retyped.tx.inputs[0].signature_script.len() - 1;
            retyped.tx.inputs[0].signature_script[last] =
                if hash_type == SIG_HASH_NONE { SIG_HASH_ALL.to_u8() } else { SIG_HASH_NONE.to_u8() };
            assert!(!verify_input_signature(&retyped.as_verifiable(), 0).unwrap());
        }

        // Malformed signature scripts are not valid signatures
        let mut signable = SignableTransaction::with_entries(tx.clone(), entries.clone());
        for script in [vec![], vec![65u8; 10], vec![64u8; 66], {
            let mut s = vec![65u8; 66];
            s[65] = 0xff;
            s
        }] {
            signable.tx.inputs[0].signature_script = script;
            assert!(!verify_input_signature(&signable.as_verifiable(), 0).unwrap());
        }

        // Inputs that do not spend a Schnorr pay-to-public-key output, or do not exist, are errors
        assert!(verify_input_signature(&signable.as_verifiable(), 2).is_err());
        let mut p2sh_entries = entries.clone();
        p2sh_entries[0].script_public_key = ScriptPublicKey::new(0, ScriptVec::from_slice(&[0xaa, 32, 0, 0x87]));
        let p2sh = SignableTransaction::with_entries(tx, p2sh_entries);
        assert!(verify_input_signature(&p2sh.as_verifiable(), 0).is_err());
    }

    #[test]
    fn test_and_verify_sign() {
        let secp = Secp256k1::new();
        let (secret_key, public_key) = secp.generate_keypair(&mut rand::thread_rng());
        let script_pub_key = ScriptVec::from_slice(&public_key.serialize());

        let (secret_key2, public_key2) = secp.generate_keypair(&mut rand::thread_rng());
        let script_pub_key2 = ScriptVec::from_slice(&public_key2.serialize());

        let prev_tx_id = TransactionId::from_str("880eb9819a31821d9d2399e2f35e2433b72637e393d71ecc9b8d0250f49153c3").unwrap();
        let unsigned_tx = Transaction::new(
            0,
            vec![
                TransactionInput {
                    previous_outpoint: TransactionOutpoint { transaction_id: prev_tx_id, index: 0 },
                    signature_script: vec![],
                    sequence: 0,
                    compute_commit: SigopCount(0).into(),
                },
                TransactionInput {
                    previous_outpoint: TransactionOutpoint { transaction_id: prev_tx_id, index: 1 },
                    signature_script: vec![],
                    sequence: 1,
                    compute_commit: SigopCount(0).into(),
                },
                TransactionInput {
                    previous_outpoint: TransactionOutpoint { transaction_id: prev_tx_id, index: 2 },
                    signature_script: vec![],
                    sequence: 2,
                    compute_commit: SigopCount(0).into(),
                },
            ],
            vec![
                TransactionOutput { value: 300, script_public_key: ScriptPublicKey::new(0, script_pub_key.clone()), covenant: None },
                TransactionOutput { value: 300, script_public_key: ScriptPublicKey::new(0, script_pub_key.clone()), covenant: None },
            ],
            1615462089000,
            SubnetworkId::from_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            0,
            vec![],
        );

        let entries = vec![
            UtxoEntry {
                amount: 100,
                script_public_key: ScriptPublicKey::new(0, script_pub_key.clone()),
                block_daa_score: 0,
                is_coinbase: false,
                covenant_id: None,
            },
            UtxoEntry {
                amount: 200,
                script_public_key: ScriptPublicKey::new(0, script_pub_key),
                block_daa_score: 0,
                is_coinbase: false,
                covenant_id: None,
            },
            UtxoEntry {
                amount: 300,
                script_public_key: ScriptPublicKey::new(0, script_pub_key2),
                block_daa_score: 0,
                is_coinbase: false,
                covenant_id: None,
            },
        ];
        let signed_tx = sign_with_multiple(
            SignableTransaction::with_entries(unsigned_tx, entries),
            vec![secret_key.secret_bytes(), secret_key2.secret_bytes()],
        );

        assert!(verify(&signed_tx.as_verifiable()).is_ok());
    }

    #[test]
    fn test_signers_assign_version_appropriate_input_mass() {
        let secp = Secp256k1::new();
        let (secret_key, public_key) = secp.generate_keypair(&mut rand::thread_rng());
        let script_pub_key = ScriptVec::from_slice(&public_key.serialize());
        let prev_tx_id = TransactionId::from_str("880eb9819a31821d9d2399e2f35e2433b72637e393d71ecc9b8d0250f49153c3").unwrap();

        let build_unsigned_tx = |version| {
            Transaction::new(
                version,
                vec![TransactionInput {
                    previous_outpoint: TransactionOutpoint { transaction_id: prev_tx_id, index: 0 },
                    signature_script: vec![],
                    sequence: 0,
                    compute_commit: SigopCount(0).into(),
                }],
                vec![TransactionOutput {
                    value: 100,
                    script_public_key: ScriptPublicKey::new(0, script_pub_key.clone()),
                    covenant: None,
                }],
                0,
                SubnetworkId::from_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                0,
                vec![],
            )
        };
        let entry = UtxoEntry {
            amount: 100,
            script_public_key: ScriptPublicKey::new(0, script_pub_key.clone()),
            block_daa_score: 0,
            is_coinbase: false,
            covenant_id: None,
        };

        let signed_v0 = sign(
            SignableTransaction::with_entries(build_unsigned_tx(0), vec![entry.clone()]),
            secp256k1::Keypair::from_secret_key(secp256k1::SECP256K1, &secret_key),
        );
        assert_eq!(signed_v0.tx.inputs[0].compute_commit, SigopCount(1).into());

        let signed_v1 = sign(
            SignableTransaction::with_entries(build_unsigned_tx(1), vec![entry.clone()]),
            secp256k1::Keypair::from_secret_key(secp256k1::SECP256K1, &secret_key),
        );
        assert_eq!(
            signed_v1.tx.inputs[0].compute_commit,
            ComputeBudget(MAINNET_PARAMS.mass_per_sig_op.div_ceil(GRAMS_PER_COMPUTE_BUDGET_UNIT) as u16).into()
        );

        let signed_multi_v0 = sign_with_multiple(
            SignableTransaction::with_entries(build_unsigned_tx(0), vec![entry.clone()]),
            vec![secret_key.secret_bytes()],
        );
        assert_eq!(signed_multi_v0.tx.inputs[0].compute_commit, SigopCount(1).into());

        let signed_multi_v1 =
            sign_with_multiple(SignableTransaction::with_entries(build_unsigned_tx(1), vec![entry]), vec![secret_key.secret_bytes()]);
        assert_eq!(
            signed_multi_v1.tx.inputs[0].compute_commit,
            ComputeBudget(MAINNET_PARAMS.mass_per_sig_op.div_ceil(GRAMS_PER_COMPUTE_BUDGET_UNIT) as u16).into()
        );
    }
}
