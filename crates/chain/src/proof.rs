//! EIP-1186 paths from a pinned canonical state; no database format or consensus changes.
use crate::{trie_state::TrieDb, Error, Result, StateAccount, StateAt};
use eth_trie::Trie;
use qtsos_protocol::{keccak256, Address, U256};

pub const MAX_PROOF_STORAGE_KEYS: usize = 256;
pub const MAX_PROOF_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub struct StorageProof {
    pub key: U256,
    pub value: U256,
    pub proof: Vec<Vec<u8>>,
}

#[derive(Debug)]
pub struct AccountProof {
    pub address: Address,
    pub account: StateAccount,
    pub account_proof: Vec<Vec<u8>>,
    pub storage_proof: Vec<StorageProof>,
}

fn charge(bytes: &mut usize, proof: &[Vec<u8>]) -> Result<()> {
    for node in proof {
        *bytes = bytes
            .checked_add(node.len())
            .ok_or_else(|| Error::LimitExceeded("proof byte budget exceeded".into()))?;
        if *bytes > MAX_PROOF_BYTES {
            return Err(Error::LimitExceeded("proof byte budget exceeded".into()));
        }
    }
    Ok(())
}

impl StateAt<'_> {
    pub fn proof(&self, address: Address, slots: &[U256]) -> Result<AccountProof> {
        if slots.len() > MAX_PROOF_STORAGE_KEYS {
            return Err(Error::LimitExceeded(format!(
                "proof storage key count exceeds {MAX_PROOF_STORAGE_KEYS}"
            )));
        }
        let db = TrieDb::new(self.chain.store.db.clone());
        let account_proof = db
            .open(self.header.state_root)?
            .get_proof(keccak256(address).as_slice())
            .map_err(|e| crate::invalid(format!("account proof: {e}")))?;
        let mut bytes = 0;
        charge(&mut bytes, &account_proof)?;
        let account = self.account_info(address)?.unwrap_or_default();
        let mut storage_proof = Vec::with_capacity(slots.len());
        if !slots.is_empty() {
            let mut storage = db.open(account.storage_root)?;
            for key in slots {
                let proof = storage
                    .get_proof(keccak256(key.to_be_bytes::<32>()).as_slice())
                    .map_err(|e| crate::invalid(format!("storage proof: {e}")))?;
                charge(&mut bytes, &proof)?;
                let value = self.chain.store.storage_at(account.storage_root, *key)?;
                storage_proof.push(StorageProof {
                    key: *key,
                    value,
                    proof,
                });
            }
        }
        Ok(AccountProof {
            address,
            account,
            account_proof,
            storage_proof,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proof_byte_budget_accepts_boundary_and_rejects_overflow() {
        let mut bytes = MAX_PROOF_BYTES - 1;
        assert!(charge(&mut bytes, &[vec![0]]).is_ok());
        assert!(matches!(
            charge(&mut bytes, &[vec![0]]),
            Err(Error::LimitExceeded(_))
        ));
        let mut bytes = usize::MAX;
        assert!(charge(&mut bytes, &[vec![0]]).is_err());
    }
}
