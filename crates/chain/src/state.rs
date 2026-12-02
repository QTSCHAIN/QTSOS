//! Legacy v1 records and the independent in-memory test oracle. Live execution uses trie_state.
use crate::{invalid, Result};
use qtsos_protocol::{
    block::trie_root, keccak256, safe_rlp as r, spec::GenesisAccount, Address, B256, U256,
};
use revm::{
    primitives::{AccountInfo, Bytecode},
    Database,
};
use std::collections::BTreeMap;

pub type Account = GenesisAccount;

#[derive(Clone, Debug, Default)]
pub(crate) struct WorldState {
    pub accounts: BTreeMap<Address, Account>,
    pub block_hashes: BTreeMap<u64, B256>,
}

pub(crate) fn state_root(accounts: &BTreeMap<Address, Account>) -> B256 {
    trie_root(
        accounts
            .iter()
            .map(|(address, account)| {
                let storage = trie_root(
                    account
                        .storage
                        .iter()
                        .filter(|(_, v)| **v != U256::ZERO)
                        .map(|(key, value)| {
                            (keccak256(key.to_be_bytes::<32>()).to_vec(), r::uint(*value))
                        })
                        .collect(),
                );
                (
                    keccak256(address).to_vec(),
                    r::list(&[
                        r::number(account.nonce),
                        r::uint(account.balance),
                        r::bytes(storage.as_slice()),
                        r::bytes(keccak256(&account.code).as_slice()),
                    ]),
                )
            })
            .collect(),
    )
}

impl WorldState {
    #[cfg(test)]
    pub fn apply(&mut self, changes: revm::primitives::EvmState) {
        for (address, change) in changes {
            if !change.is_touched() {
                continue;
            }
            if change.is_selfdestructed() || change.is_empty() {
                self.accounts.remove(&address);
                continue;
            }
            let created = change.is_created();
            let account = self.accounts.entry(address).or_insert_with(|| Account {
                nonce: 0,
                balance: U256::ZERO,
                code: Vec::new(),
                storage: BTreeMap::new(),
            });
            if created {
                account.storage.clear();
            }
            account.nonce = change.info.nonce;
            account.balance = change.info.balance;
            if let Some(code) = change.info.code {
                account.code = code.original_bytes().to_vec();
            }
            for (key, slot) in change.storage {
                if slot.present_value == U256::ZERO {
                    account.storage.remove(&key);
                } else {
                    account.storage.insert(key, slot.present_value);
                }
            }
        }
    }
}

impl Database for WorldState {
    type Error = crate::Error;
    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>> {
        Ok(self.accounts.get(&address).map(|account| AccountInfo {
            nonce: account.nonce,
            balance: account.balance,
            code_hash: keccak256(&account.code),
            code: Some(Bytecode::new_raw(account.code.clone().into())),
        }))
    }
    fn code_by_hash(&mut self, hash: B256) -> Result<Bytecode> {
        if hash == keccak256([]) {
            return Ok(Bytecode::default());
        }
        self.accounts
            .values()
            .find(|a| keccak256(&a.code) == hash)
            .map(|a| Bytecode::new_raw(a.code.clone().into()))
            .ok_or_else(|| invalid("code hash missing from QTSOS state"))
    }
    fn storage(&mut self, address: Address, index: U256) -> Result<U256> {
        Ok(self
            .accounts
            .get(&address)
            .and_then(|a| a.storage.get(&index))
            .copied()
            .unwrap_or_default())
    }
    fn block_hash(&mut self, number: u64) -> Result<B256> {
        self.block_hashes
            .get(&number)
            .copied()
            .ok_or_else(|| invalid(format!("canonical BLOCKHASH {number} missing")))
    }
}

#[cfg(test)]
pub(crate) fn encode_account(account: &Account) -> Vec<u8> {
    r::list(&[
        r::number(account.nonce),
        r::uint(account.balance),
        r::bytes(&account.code),
        r::list(
            &account
                .storage
                .iter()
                .map(|(key, value)| r::list(&[r::uint(*key), r::uint(*value)]))
                .collect::<Vec<_>>(),
        ),
    ])
}

pub(crate) fn decode_account(raw: &[u8]) -> Result<Account> {
    let root = r::decode(raw)?;
    let f = root.list()?;
    if f.len() != 4 {
        return Err(invalid("invalid QTSOS account record"));
    }
    let mut storage = BTreeMap::new();
    for pair in f[3].list()? {
        let fields = pair.list()?;
        if fields.len() != 2 {
            return Err(invalid("invalid QTSOS storage record"));
        }
        let key = fields[0].uint()?;
        let value = fields[1].uint()?;
        if value == U256::ZERO || storage.insert(key, value).is_some() {
            return Err(invalid("zero or duplicate QTSOS storage record"));
        }
    }
    Ok(Account {
        nonce: f[0].u64()?,
        balance: f[1].uint()?,
        code: f[2].bytes()?.to_vec(),
        storage,
    })
}
