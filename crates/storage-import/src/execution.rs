use crate::{BonsaiDb, Error, Result};
use qtsos_protocol::{keccak256, Address, ChainSpec, B256, U256};
use revm::{
    primitives::{AccountInfo, Bytecode, SpecId, TxKind},
    Database, Evm,
};
use serde::Serialize;
use std::collections::HashMap;

pub struct RevmDatabase<'a> {
    db: &'a BonsaiDb,
    codes: HashMap<B256, Bytecode>,
}
impl<'a> RevmDatabase<'a> {
    pub fn new(db: &'a BonsaiDb) -> Self {
        Self {
            db,
            codes: HashMap::new(),
        }
    }
}
impl Database for RevmDatabase<'_> {
    type Error = Error;
    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>> {
        let Some(account) = self.db.account(address)? else {
            return Ok(None);
        };
        let code = Bytecode::new_raw(self.db.code(address, account.code_hash)?.into());
        self.codes.insert(account.code_hash, code.clone());
        Ok(Some(AccountInfo {
            balance: account.balance,
            nonce: account.nonce,
            code_hash: account.code_hash,
            code: Some(code),
        }))
    }
    fn code_by_hash(&mut self, hash: B256) -> Result<Bytecode> {
        if hash == keccak256([]) {
            return Ok(Bytecode::default());
        }
        if let Some(code) = self.codes.get(&hash) {
            return Ok(code.clone());
        }
        if let Some(code) = self.db.get(crate::CODE, hash.as_slice())? {
            if keccak256(&code) == hash {
                return Ok(Bytecode::new_raw(code.into()));
            }
        }
        Err(Error::Unavailable(
            "code_by_hash requires previously resolved account or code-hash indexed code".into(),
        ))
    }
    fn storage(&mut self, address: Address, index: U256) -> Result<U256> {
        self.db.storage(address, index)
    }
    fn block_hash(&mut self, number: u64) -> Result<B256> {
        self.db
            .canonical_hash(number)?
            .ok_or_else(|| Error::Unavailable(format!("BLOCKHASH input {number} unavailable")))
    }
}

#[derive(Debug, Serialize)]
pub struct CallReport {
    pub block_number: u64,
    pub block_hash: B256,
    pub success: bool,
    pub gas_used: u64,
    pub output: String,
    pub logs: usize,
    pub persisted: bool,
}
pub fn call(
    db: &BonsaiDb,
    spec: &ChainSpec,
    caller: Address,
    to: Address,
    data: Vec<u8>,
    gas: u64,
) -> Result<CallReport> {
    let header = db.world_header()?;
    if gas == 0 || gas > header.gas_limit {
        return Err(Error::Unsupported(
            "call gas must be nonzero and within snapshot block gas limit".into(),
        ));
    }
    if db.header(0)?.hash()? != spec.genesis.hash()? {
        return Err(Error::Corrupt(
            "snapshot genesis differs from chain specification".into(),
        ));
    }
    let mut evm = Evm::builder()
        .with_db(RevmDatabase::new(db))
        .with_spec_id(SpecId::LONDON)
        .modify_cfg_env(|cfg| {
            cfg.chain_id = spec.chain_id;
            cfg.limit_contract_code_size = Some(spec.contract_size_limit);
            cfg.disable_balance_check = true;
            cfg.disable_eip3607 = true;
        })
        .modify_block_env(|block| {
            block.number = U256::from(header.number);
            // Besu's EVM COINBASE reads the computed mining beneficiary. Header coinbase
            // remains the QBFT proposer and is validated separately by the consensus module.
            block.coinbase = spec.mining_beneficiary.unwrap_or(header.beneficiary);
            block.timestamp = U256::from(header.timestamp);
            block.gas_limit = U256::from(header.gas_limit);
            block.basefee = header.base_fee;
            block.difficulty = header.difficulty;
            block.prevrandao = None;
        })
        .modify_tx_env(|tx| {
            tx.caller = caller;
            tx.transact_to = TxKind::Call(to);
            tx.gas_limit = gas;
            tx.gas_price = header.base_fee;
            tx.data = data.into();
            tx.chain_id = Some(spec.chain_id);
        })
        .build();
    let result = evm
        .transact()
        .map_err(|e| Error::Corrupt(format!("read-only EVM call failed: {e:?}")))?
        .result;
    Ok(CallReport {
        block_number: header.number,
        block_hash: header.hash()?,
        success: result.is_success(),
        gas_used: result.gas_used(),
        output: format!(
            "0x{}",
            hex::encode(result.output().map(|v| v.as_ref()).unwrap_or_default())
        ),
        logs: result.logs().len(),
        persisted: false,
    })
}
