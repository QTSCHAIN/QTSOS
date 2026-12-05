//! QTSOS-owned chain storage and execute-then-commit import. No Besu database dependency.
mod access_list;
pub use access_list::{
    AccessListResult, MAX_ACCESS_LIST_ACCOUNTS, MAX_ACCESS_LIST_GAS, MAX_ACCESS_LIST_INPUT_BYTES,
    MAX_ACCESS_LIST_ITERATIONS, MAX_ACCESS_LIST_STORAGE_KEYS,
};
mod auth;
mod execution;
mod history;
pub use history::{StateAt, StateHistoryInfo, MAX_HISTORY_WINDOW};
mod proof;
pub use proof::{AccountProof, StorageProof, MAX_PROOF_BYTES, MAX_PROOF_STORAGE_KEYS};
mod proposal;
mod simulation;
mod state;
mod store;
mod trie_state;
pub use proposal::{replace_round, with_consensus_seals};
pub use simulation::{CallRequest, CallResult};
pub use trie_state::StateAccount;
#[cfg(test)]
#[path = "../../../tests/common/mod.rs"]
mod test_support;

use qtsos_protocol::{
    block::HeaderSummary, safe_rlp as r, Address, Block, ChainSpec, ConsensusVerifier, Header,
    QbftVerifier, B256, U256,
};
use serde::Serialize;
use state::state_root;
pub use state::Account;
use std::path::Path;
use store::{Metadata, Store};
use trie_state::StateView;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("chain validation failed: {0}")]
    Invalid(String),
    #[error("resource limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("state at block {requested} unavailable; retained range {earliest}..={latest}")]
    StateUnavailable {
        requested: u64,
        earliest: u64,
        latest: u64,
    },
    #[error(transparent)]
    Protocol(#[from] qtsos_protocol::Error),
    #[error(transparent)]
    Database(#[from] rocksdb::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

#[derive(Serialize)]
pub struct ChainInfo {
    pub client: &'static str,
    pub storage: &'static str,
    pub schema_version: u32,
    pub chain_id: u64,
    pub head: HeaderSummary,
    pub account_count: usize,
    pub validator_count: usize,
    pub execution_verified: bool,
}
#[derive(Serialize)]
pub struct ImportReport {
    pub number: u64,
    pub hash: B256,
    pub transactions: usize,
    pub gas_used: u64,
    pub state_root: B256,
    pub receipts_root: B256,
    pub execution_verified: bool,
    pub persisted: bool,
}

/// All block-import callers cross this interface; consensus and execution cannot be bypassed.
pub struct Chain {
    hybrid_registry: Option<qtsos_protocol::auth::KeyRegistry>,
    store: Store,
    verifier: QbftVerifier,
    metadata: Metadata,
    head: Header,
    poisoned: bool,
}
impl Chain {
    pub fn open(root: impl AsRef<Path>, spec: ChainSpec) -> Result<Self> {
        let mut verifier = QbftVerifier::new(spec.clone())?;
        if state_root(&spec.alloc) != spec.genesis.state_root {
            return Err(invalid("genesis allocation root mismatch"));
        }
        let (store, existing) = Store::open(root.as_ref(), &spec)?;
        let metadata = match existing {
            Some(meta) => {
                if meta.version == 1 {
                    return Err(invalid("QTSOS v1 database requires explicit migration: qtsos migrate --backup-dir <NEW_DIRECTORY>"));
                }
                meta
            }
            None => {
                let meta = Metadata::genesis(&spec, verifier.snapshot.clone())?;
                let genesis = Block::decode(&r::list(&[
                    spec.genesis.raw.clone(),
                    r::list(&[]),
                    r::list(&[]),
                ]))?;
                let changes = StateView::allocation(&store, &spec.alloc)?;
                if changes.root != spec.genesis.state_root {
                    return Err(invalid("incremental genesis root mismatch"));
                }
                store.commit(&changes, &genesis, &[], &meta)?;
                meta
            }
        };
        let genesis = store.block(0)?;
        genesis.verify_body()?;
        if genesis.header.hash()? != spec.genesis.hash()? {
            return Err(invalid("stored genesis differs from chain specification"));
        }
        // The local atomic checkpoint is trusted on normal startup. Full authenticated
        // history and state traversal are available separately through audit(), not repeated here.
        let tip = store.block(metadata.head_number)?;
        tip.verify_body()?;
        if qtsos_protocol::block::ordered_root(&store.receipts(metadata.head_number)?)
            != tip.header.receipts_root
        {
            return Err(invalid("stored head receipts root mismatch"));
        }
        let parent = tip.header;
        if parent.hash()? != metadata.head_hash || parent.state_root != metadata.state_root {
            return Err(invalid("QTSOS head metadata does not match stored chain"));
        }
        verifier.snapshot = metadata.validators.clone();
        if verifier.snapshot.validators.is_empty()
            || verifier
                .snapshot
                .add_votes
                .values()
                .chain(verifier.snapshot.drop_votes.values())
                .any(|voters| !voters.is_subset(&verifier.snapshot.validators))
        {
            return Err(invalid("invalid persisted validator checkpoint"));
        }
        store.validate_root(metadata.state_root)?;
        let hybrid_registry = auth::checkpoint(&spec, &metadata.hybrid_registry)?;
        if let Some(registry) = &hybrid_registry {
            let expected = if metadata.head_number == 0 {
                auth::genesis_registry(&spec)?
                    .ok_or_else(|| invalid("missing genesis registry"))?
                    .digest()?
            } else {
                let extra = qtsos_protocol::shieldbft::ExtraData::decode(&parent.extra_data)?;
                qtsos_protocol::auth::BlockAuthentication::decode(
                    extra
                        .hybrid
                        .as_deref()
                        .ok_or_else(|| invalid("head registry commitment missing"))?,
                )?
                .registry_root
            };
            if registry.digest()? != expected {
                return Err(invalid(
                    "registry checkpoint root differs from committed head",
                ));
            }
        }
        verifier.registry = hybrid_registry.clone();
        store.ensure_indexes(metadata.head_number)?;
        Ok(Self {
            hybrid_registry,
            store,
            verifier,
            metadata,
            head: parent,
            poisoned: false,
        })
    }
    pub fn head(&self) -> &Header {
        &self.head
    }
    pub fn ensure_signing_state_healthy(&self) -> Result<()> {
        if self.poisoned {
            Err(invalid(
                "chain database write outcome uncertain; refusing consensus signing",
            ))
        } else {
            Ok(())
        }
    }
    pub fn spec(&self) -> &ChainSpec {
        &self.verifier.spec
    }
    pub fn chain_id(&self) -> u64 {
        self.verifier.spec.chain_id
    }
    /// Validators after applying the head block's votes, used to certify the next block.
    pub fn pending_validators(&self) -> Vec<Address> {
        self.verifier.snapshot.validators.iter().copied().collect()
    }
    /// Avoid repeating our already-counted vote and starving other local proposals.
    pub fn vote_needed(&self, recipient: Address, add: bool, author: Address) -> bool {
        let snapshot = &self.verifier.snapshot;
        if !snapshot.validators.contains(&author)
            || snapshot.validators.contains(&recipient) == add
            || (!add && snapshot.validators.len() <= 1)
        {
            return false;
        }
        let votes = if add {
            &snapshot.add_votes
        } else {
            &snapshot.drop_votes
        };
        !votes
            .get(&recipient)
            .is_some_and(|voters| voters.contains(&author))
    }
    pub fn genesis_hash(&self) -> Result<B256> {
        Ok(self.verifier.spec.genesis.hash()?)
    }
    pub fn block(&self, number: u64) -> Result<Block> {
        if number > self.head.number {
            return Err(invalid("block is beyond QTSOS canonical head"));
        }
        self.store.block(number)
    }
    pub fn receipts(&self, number: u64) -> Result<Vec<Vec<u8>>> {
        if number > self.head.number {
            return Err(invalid("receipts are beyond QTSOS canonical head"));
        }
        self.store.receipts(number)
    }
    pub fn block_by_hash(&self, hash: B256) -> Result<Option<Block>> {
        let Some(number) = self.store.block_number(hash)? else {
            return Ok(None);
        };
        let block = self.block(number)?;
        if block.header.hash()? != hash {
            return Err(invalid("corrupt block lookup index"));
        }
        Ok(Some(block))
    }
    pub fn transaction_by_hash(&self, hash: B256) -> Result<Option<(Block, usize)>> {
        let Some((number, index)) = self.store.transaction_location(hash)? else {
            return Ok(None);
        };
        let block = self.block(number)?;
        if block
            .transactions
            .get(index)
            .is_none_or(|raw| qtsos_protocol::keccak256(raw) != hash)
        {
            return Err(invalid("corrupt transaction lookup index"));
        }
        Ok(Some((block, index)))
    }
    /// Explicit full account export; ordinary EVM and RPC reads use account_info/code/storage.
    pub fn account(&self, address: Address) -> Result<Option<Account>> {
        self.state_at(self.head.number)?.account(address)
    }
    pub fn account_info(&self, address: Address) -> Result<Option<StateAccount>> {
        self.state_at(self.head.number)?.account_info(address)
    }
    pub fn code(&self, address: Address) -> Result<Vec<u8>> {
        self.state_at(self.head.number)?.code(address)
    }
    pub fn storage(&self, address: Address, slot: U256) -> Result<U256> {
        self.state_at(self.head.number)?.storage(address, slot)
    }
    /// Verify all stored certificates/receipts and independently rebuild the current state root.
    pub fn audit(&self) -> Result<serde_json::Value> {
        verify_history(&self.store, &self.verifier.spec, &self.metadata)?;
        let accounts = self.store.export_state(self.head.state_root)?;
        if state_root(&accounts) != self.head.state_root
            || accounts.len() as u64 != self.metadata.account_count
        {
            return Err(invalid("full state audit root/count mismatch"));
        }
        Ok(
            serde_json::json!({"height":self.head.number,"hash":self.head.hash()?,"stateRoot":self.head.state_root,"accounts":accounts.len(),"certificates":true,"storedReceipts":true,"fullStateRebuild":true,"reexecutedHistory":false}),
        )
    }
    /// Keep all promised state roots and historical blocks/receipts.
    pub fn prune_state(&self) -> Result<serde_json::Value> {
        self.ensure_signing_state_healthy()?;
        let history = self.state_history();
        let mut roots = std::collections::BTreeSet::new();
        for number in history.earliest_available_block..=self.head.number {
            roots.insert(self.block(number)?.header.state_root);
        }
        let mut report = self
            .store
            .prune_state(&roots.into_iter().collect::<Vec<_>>())?;
        report["stateHistory"] = serde_json::to_value(history)?;
        report["stateRoot"] = serde_json::json!(self.head.state_root);
        report["accounts"] = serde_json::json!(self.metadata.account_count);
        report["height"] = serde_json::json!(self.head.number);
        Ok(report)
    }
    pub fn migrate(
        root: impl AsRef<Path>,
        spec: ChainSpec,
        backup_root: impl AsRef<Path>,
    ) -> Result<()> {
        if !root.as_ref().join("chain.db/CURRENT").is_file() {
            return Err(invalid("migration source database does not exist"));
        }
        let (store, existing) = Store::open(root.as_ref(), &spec)?;
        let mut meta = existing.ok_or_else(|| invalid("database does not exist"))?;
        if meta.version != 1 {
            return Err(invalid("migration requires a v1 database"));
        }
        verify_history(&store, &spec, &meta)?;
        store.migrate(&mut meta, backup_root.as_ref())
    }
    pub fn info(&self) -> Result<ChainInfo> {
        Ok(ChainInfo {
            client: "QTSOS",
            storage: "QTSOS_CHAIN",
            schema_version: self.metadata.version,
            chain_id: self.chain_id(),
            head: self.head.summary()?,
            account_count: usize::try_from(self.metadata.account_count)
                .map_err(|_| invalid("account count exceeds platform size"))?,
            validator_count: self.verifier.snapshot.validators.len(),
            execution_verified: true,
        })
    }
    pub fn import(&mut self, block: &Block) -> Result<ImportReport> {
        if self.poisoned {
            return Err(invalid(
                "database write outcome uncertain; reopen QTSOS before importing again",
            ));
        }
        let mut verifier = self.verifier.clone();
        if block.header.base_fee != self.head.next_base_fee()? {
            return Err(invalid(
                "block base fee differs from parent-derived London base fee",
            ));
        }
        verifier.verify_next(&self.head, block)?;
        let hybrid_registry = self
            .hybrid_registry
            .as_ref()
            .map(|r| auth::verify_block(&verifier.spec, r, block))
            .transpose()?;
        let mut view = StateView::new(&self.store, self.head.state_root);
        let executed = execution::execute(&mut view, &verifier.spec, block)?;
        auth::check_reserved_code(&mut view, &verifier.spec)?;
        let changes = view.finish()?;
        if executed.gas_used != block.header.gas_used {
            return Err(invalid("executed gasUsed differs from header"));
        }
        if executed.logs_bloom != block.header.logs_bloom {
            return Err(invalid("executed logsBloom differs from header"));
        }
        if executed.receipts_root != block.header.receipts_root {
            return Err(invalid("executed receiptsRoot differs from header"));
        }
        if changes.root != block.header.state_root {
            return Err(invalid("executed stateRoot differs from header"));
        }
        let hash = block.header.hash()?;
        let mut meta = self.metadata.clone();
        if let Some(registry) = &hybrid_registry {
            meta.hybrid_registry = Some(
                String::from_utf8(registry.to_json()?)
                    .map_err(|_| invalid("registry JSON encoding failed"))?,
            );
        }
        meta.head_number = block.header.number;
        meta.head_hash = hash;
        meta.state_root = changes.root;
        if let Some(policy) = &mut meta.state_history {
            policy.earliest = policy
                .earliest
                .max(meta.head_number.saturating_sub(policy.window - 1));
        }
        meta.validators = verifier.snapshot.clone();
        meta.account_count = meta
            .account_count
            .checked_add_signed(changes.account_delta)
            .ok_or_else(|| invalid("account count overflow"))?;
        if let Err(error) = self
            .store
            .commit(&changes, block, &executed.receipts, &meta)
        {
            self.poisoned = true;
            return Err(error);
        }
        self.verifier = verifier;
        self.hybrid_registry = hybrid_registry;
        self.metadata = meta;
        self.head = block.header.clone();
        Ok(ImportReport {
            number: block.header.number,
            hash,
            transactions: block.transactions.len(),
            gas_used: executed.gas_used,
            state_root: changes.root,
            receipts_root: executed.receipts_root,
            execution_verified: true,
            persisted: true,
        })
    }
}

fn verify_history(store: &Store, spec: &ChainSpec, meta: &Metadata) -> Result<()> {
    let genesis = store.block(0)?;
    genesis.verify_body()?;
    if genesis.header.hash()? != spec.genesis.hash()? {
        return Err(invalid("stored genesis differs from chain specification"));
    }
    let mut verifier = QbftVerifier::new(spec.clone())?;
    let mut registry = auth::genesis_registry(spec)?;
    let mut parent = genesis.header;
    for height in 1..=meta.head_number {
        let block = store.block(height)?;
        verifier.verify_next(&parent, &block)?;
        if let Some(current) = &registry {
            registry = Some(auth::verify_block(spec, current, &block)?);
        }
        if qtsos_protocol::block::ordered_root(&store.receipts(height)?)
            != block.header.receipts_root
        {
            return Err(invalid("stored receipts root mismatch"));
        }
        parent = block.header;
    }
    if parent.hash()? != meta.head_hash
        || parent.state_root != meta.state_root
        || verifier.snapshot != meta.validators
    {
        return Err(invalid(
            "QTSOS head or validator metadata does not match stored chain",
        ));
    }
    let checkpoint = auth::checkpoint(spec, &meta.hybrid_registry)?;
    if registry.as_ref().map(|r| r.digest()).transpose()?
        != checkpoint.as_ref().map(|r| r.digest()).transpose()?
    {
        return Err(invalid(
            "audited registry differs from persisted checkpoint",
        ));
    }
    Ok(())
}
