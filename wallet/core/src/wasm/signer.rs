use crate::imports::*;
use crate::result::Result;
use js_sys::Array;
use kaspa_consensus_client::{Transaction, sign_with_multiple_v3};
use kaspa_consensus_core::hashing::sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash};
use kaspa_consensus_core::hashing::wasm::SighashType;
use kaspa_consensus_core::sign::{sign_input, verify_input_signature, verify_schnorr_hash};
use kaspa_consensus_core::tx::PopulatedTransaction;
use kaspa_consensus_core::{hashing::sighash_type::SIG_HASH_ALL, sign::verify};
use kaspa_hashes::Hash;
use kaspa_wallet_keys::privatekey::PrivateKey;
use kaspa_wallet_keys::publickey::{PublicKey, PublicKeyT};
use kaspa_wasm_core::types::HexString;
use serde_wasm_bindgen::from_value;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(extends = js_sys::Array, is_type_of = Array::is_array, typescript_type = "(PrivateKey | HexString | Uint8Array)[]")]
    #[derive(Clone, Debug, PartialEq)]
    pub type PrivateKeyArrayT;
}

impl TryFrom<PrivateKeyArrayT> for Vec<PrivateKey> {
    type Error = crate::error::Error;
    fn try_from(keys: PrivateKeyArrayT) -> std::result::Result<Self, Self::Error> {
        let mut private_keys: Vec<PrivateKey> = vec![];
        for key in keys.iter() {
            private_keys
                .push(PrivateKey::try_owned_from(key).map_err(|_| Self::Error::Custom("Unable to cast PrivateKey".to_string()))?);
        }

        Ok(private_keys)
    }
}

/// `signTransaction()` is a helper function to sign a transaction using a private key array or a signer array.
/// @category Wallet SDK
#[wasm_bindgen(js_name = "signTransaction")]
pub fn js_sign_transaction(tx: &Transaction, signer: &PrivateKeyArrayT, verify_sig: bool) -> Result<Transaction> {
    if signer.is_array() {
        let mut private_keys: Vec<[u8; 32]> = vec![];
        for key in Array::from(signer).iter() {
            let key = PrivateKey::try_cast_from(&key).map_err(|_| Error::Custom("Unable to cast PrivateKey".to_string()))?;
            private_keys.push(key.as_ref().secret_bytes());
        }

        let tx = sign_transaction(tx, &private_keys, verify_sig).map_err(|err| Error::Custom(format!("Unable to sign: {err:?}")))?;
        private_keys.zeroize();
        Ok(tx.clone())
    } else {
        Err(Error::custom("signTransaction() requires an array of signatures"))
    }
}

fn sign_transaction<'a>(tx: &'a Transaction, private_keys: &[[u8; 32]], verify_sig: bool) -> Result<&'a Transaction> {
    let tx = sign(tx, private_keys)?;
    if verify_sig {
        let (cctx, utxos) = tx.tx_and_utxos()?;
        let populated_transaction = PopulatedTransaction::new(&cctx, utxos);
        verify(&populated_transaction)?;
    }
    Ok(tx)
}

/// Sign a transaction using schnorr, returns a new transaction with the signatures added.
/// The resulting transaction may be partially signed if the supplied keys are not sufficient
/// to sign all of its inputs.
pub fn sign<'a>(tx: &'a Transaction, privkeys: &[[u8; 32]]) -> Result<&'a Transaction> {
    Ok(sign_with_multiple_v3(tx, privkeys)?.unwrap())
}

/// `createInputSignature()` is a helper function to sign a transaction input with a specific SigHash type using a private key.
/// @category Wallet SDK
#[wasm_bindgen(js_name = "createInputSignature")]
pub fn create_input_signature(
    tx: &Transaction,
    input_index: u8,
    private_key: &PrivateKey,
    sighash_type: Option<SighashType>,
) -> Result<HexString> {
    let (cctx, utxos) = tx.tx_and_utxos()?;
    let populated_transaction = PopulatedTransaction::new(&cctx, utxos);

    let signature = sign_input(
        &populated_transaction,
        input_index.into(),
        &private_key.secret_bytes(),
        sighash_type.unwrap_or(SighashType::All).into(),
    );

    Ok(signature.to_hex().into())
}

/// `calcSchnorrSignatureHash()` returns the signature hash that a Schnorr signature of the given input commits to,
/// computed as consensus computes it. The transaction must carry the UTXO entries spent by its inputs.
/// @category Wallet SDK
#[wasm_bindgen(js_name = "calcSchnorrSignatureHash")]
pub fn calc_schnorr_signature_hash_js(tx: &Transaction, input_index: u32, sighash_type: Option<SighashType>) -> Result<HexString> {
    let (cctx, utxos) = tx.tx_and_utxos()?;
    let input_index = input_index as usize;
    if input_index >= cctx.inputs.len() {
        return Err(Error::custom(format!("Input index {input_index} is out of range")));
    }
    let populated_transaction = PopulatedTransaction::new(&cctx, utxos);
    let reused_values = SigHashReusedValuesUnsync::new();
    let hash = calc_schnorr_signature_hash(
        &populated_transaction,
        input_index,
        sighash_type.unwrap_or(SighashType::All).into(),
        &reused_values,
    );
    Ok(hash.to_hex().into())
}

/// `verifySchnorrSignature()` verifies a 64-byte Schnorr signature (hex) over a 32-byte message hash (hex), such as
/// the result of {@link calcSchnorrSignatureHash}, with the x-only form of the given public key.
/// Returns `false` if the signature does not verify.
/// @category Wallet SDK
#[wasm_bindgen(js_name = "verifySchnorrSignature")]
pub fn verify_schnorr_signature_js(public_key: &PublicKeyT, hash: HexString, signature: HexString) -> Result<bool> {
    let public_key = PublicKey::try_owned_from(public_key)?;
    let hash = Hash::from_str(&String::try_from(hash).map_err(Error::custom)?).map_err(|_| Error::custom("Invalid hash"))?;
    let signature = String::try_from(signature).map_err(Error::custom)?;
    let mut signature_bytes = [0u8; 64];
    if signature.len() != 128 {
        return Ok(false);
    }
    faster_hex::hex_decode(signature.as_bytes(), &mut signature_bytes)?;
    let Ok(signature) = secp256k1::schnorr::Signature::from_slice(&signature_bytes) else { return Ok(false) };
    Ok(verify_schnorr_hash(&public_key.xonly_public_key, &hash, &signature))
}

/// `verifyInputSignature()` checks the Schnorr signature of an input that spends a pay-to-public-key output the way
/// consensus would: a single 65-byte push of the signature and its sighash type, verified against the public key of
/// the spent output. The transaction must carry the UTXO entries spent by its inputs.
/// Returns `false` if the signature is malformed or does not verify; throws if the input does not exist or does not
/// spend a Schnorr pay-to-public-key output.
/// @category Wallet SDK
#[wasm_bindgen(js_name = "verifyInputSignature")]
pub fn verify_input_signature_js(tx: &Transaction, input_index: u32) -> Result<bool> {
    let (cctx, utxos) = tx.tx_and_utxos()?;
    let populated_transaction = PopulatedTransaction::new(&cctx, utxos);
    Ok(verify_input_signature(&populated_transaction, input_index as usize)?)
}

/// @category Wallet SDK
#[wasm_bindgen(js_name=signScriptHash)]
pub fn sign_script_hash(script_hash: JsValue, privkey: &PrivateKey) -> Result<String> {
    let script_hash = from_value(script_hash)?;
    let result = sign_hash(script_hash, &privkey.into())?;
    Ok(result.to_hex())
}

fn sign_hash(sig_hash: Hash, privkey: &[u8; 32]) -> Result<Vec<u8>> {
    let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice())?;
    let schnorr_key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, privkey)?;
    let sig: [u8; 64] = *schnorr_key.sign_schnorr(msg).as_ref();
    let signature = std::iter::once(65u8).chain(sig).chain([SIG_HASH_ALL.to_u8()]).collect();
    Ok(signature)
}
