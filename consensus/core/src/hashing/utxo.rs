use super::HasherExtensions;
use crate::tx::{TransactionOutpoint, UtxoEntry};
use kaspa_hashes::HasherBase;
use kaspa_quhash::{Hash384, RecordHasher};

pub(crate) enum CovenantIdEncoding {
    /// To preserve MuHash commitments from before covenants, an absent ID added
    /// no bytes. A present ID occupies the final 32 bytes of the record.
    Legacy,
    /// QuHash starts a new commitment, so it can encode `None` as `0` and
    /// `Some(id)` as `1` followed by the ID. The tag keeps the field boundary
    /// unambiguous if more fields are appended later.
    Tagged,
}

pub(crate) fn write_utxo(
    writer: &mut impl HasherBase,
    entry: &UtxoEntry,
    outpoint: &TransactionOutpoint,
    encoding: CovenantIdEncoding,
) {
    writer
        // Outpoint
        .update(outpoint.transaction_id)
        .write_u32(outpoint.index)
        // Utxo entry
        .write_u64(entry.block_daa_score)
        .write_u64(entry.amount)
        .write_bool(entry.is_coinbase)
        .write_u16(entry.script_public_key.version())
        .write_var_bytes(entry.script_public_key.script());
    if let CovenantIdEncoding::Tagged = encoding {
        writer.write_bool(entry.covenant_id.is_some());
    }
    if let Some(covenant_id) = entry.covenant_id {
        writer.update(covenant_id);
    }
}

/// The same QuHash record digest identifies both the creation and the spend.
pub fn hash_utxo(outpoint: &TransactionOutpoint, entry: &UtxoEntry) -> Hash384 {
    let mut hasher = RecordHasher::new();
    write_utxo(&mut hasher, entry, outpoint, CovenantIdEncoding::Tagged);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        muhash::MuHashExtensions,
        tx::{ScriptPublicKey, scriptvec},
    };
    use kaspa_hashes::{Hash, ZERO_HASH};
    use kaspa_muhash::MuHash;
    use kaspa_utils::hex::FromHex;

    #[test]
    fn test_utxo_hashing() {
        let outpoint = TransactionOutpoint::new(Hash::from_bytes([0x11; 32]), 0x1234_5678);
        let script = ScriptPublicKey::new(0, scriptvec![0x51, 0x21, 0xac]);
        for (covenant_id, muhash, quhash) in [
            (
                None,
                "7effc2e7103f3dbd19d3301942c5d55445d0cd4885d0992082ba614b6005ada1",
                "ea9ac9047c1864439840d236cd2dbd2a69ef7d280cd9601a7ab661303fca6bd1954ba2e087a7bd997665ffdaa82fbb53",
            ),
            (
                Some(ZERO_HASH),
                "464e2b1dac76351ba4d7e88f9ac0e283bf9805111292f1d912cf98c2dfc84a13",
                "c4434b60e6a7e8631aff1fbfade06a9d7f38037dd14679783a6486226f9d9a97151438bd871830e245d7327cb450b887",
            ),
            (
                Some(Hash::from_bytes([0x22; 32])),
                "ddfdea518742a177ab3645b012e9608d29d78d7943e9e77a8a2ee8b4be412713",
                "a9e679a65745b999acc110ec71f69d8a5fc8212401f5658cefd31f0a262c13c2f2c07923e8dd010ff288fdaf34b1b1a5",
            ),
        ] {
            let entry = UtxoEntry::new(123_456_789, script.clone(), 0x0102_0304_0506_0708, true, covenant_id);
            assert_eq!(MuHash::from_utxo(&outpoint, &entry).finalize(), muhash.parse::<Hash>().unwrap());
            assert_eq!(hash_utxo(&outpoint, &entry), Hash384::from_bytes(FromHex::from_hex(quhash).unwrap()));
        }
    }
}
