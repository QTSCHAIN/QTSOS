//! Disk-backed Ethereum MPT state. A block's writes remain staged until all roots match.
use crate::{invalid, state::Account, store::Store, Error, Result};
use eth_trie::{EthTrie, Trie, DB as TrieDatabase};
use qtsos_protocol::{keccak256, safe_rlp as r, Address, B256, U256};
use revm::{
    primitives::{AccountInfo, Bytecode, EvmState},
    Database,
};
use rocksdb::DB;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

pub(crate) fn empty_root() -> B256 {
    keccak256([0x80])
}
pub(crate) fn key(prefix: u8, hash: &[u8]) -> Vec<u8> {
    let mut key = vec![prefix];
    key.extend_from_slice(hash);
    key
}
fn trie_error(error: impl std::fmt::Display) -> Error {
    invalid(format!("state trie: {error}"))
}

/// Account leaf fields, without loading contract bytecode or storage slots.
#[derive(Clone, Debug, serde::Serialize)]
pub struct StateAccount {
    pub nonce: u64,
    pub balance: U256,
    pub storage_root: B256,
    pub code_hash: B256,
}
impl Default for StateAccount {
    fn default() -> Self {
        Self {
            nonce: 0,
            balance: U256::ZERO,
            storage_root: empty_root(),
            code_hash: keccak256([]),
        }
    }
}
impl StateAccount {
    pub(crate) fn encode(&self) -> Vec<u8> {
        r::list(&[
            r::number(self.nonce),
            r::uint(self.balance),
            r::bytes(self.storage_root.as_slice()),
            r::bytes(self.code_hash.as_slice()),
        ])
    }
    fn decode(raw: &[u8]) -> Result<Self> {
        let root = r::decode(raw)?;
        let fields = root.list()?;
        if fields.len() != 4 || fields[2].bytes()?.len() != 32 || fields[3].bytes()?.len() != 32 {
            return Err(invalid("invalid MPT account leaf"));
        }
        Ok(Self {
            nonce: fields[0].u64()?,
            balance: fields[1].uint()?,
            storage_root: B256::from_slice(fields[2].bytes()?),
            code_hash: B256::from_slice(fields[3].bytes()?),
        })
    }
}

pub(crate) struct TrieDb {
    db: Arc<DB>,
    nodes: Mutex<BTreeMap<B256, Vec<u8>>>,
    reads: Option<Mutex<BTreeSet<B256>>>,
}
impl TrieDb {
    pub(crate) fn new(db: Arc<DB>) -> Arc<Self> {
        Arc::new(Self {
            db,
            nodes: Mutex::new(BTreeMap::new()),
            reads: None,
        })
    }
    pub(crate) fn open(self: &Arc<Self>, root: B256) -> Result<EthTrie<Self>> {
        if root == empty_root() {
            Ok(EthTrie::new(self.clone()))
        } else {
            EthTrie::from(self.clone(), root).map_err(trie_error)
        }
    }
}
impl TrieDatabase for TrieDb {
    type Error = Error;
    fn get(&self, hash: &[u8]) -> Result<Option<Vec<u8>>> {
        if hash.len() != 32 {
            return Err(invalid("invalid trie node hash length"));
        }
        let hash = B256::from_slice(hash);
        let pending = self
            .nodes
            .lock()
            .map_err(|_| invalid("trie staging lock poisoned"))?
            .get(&hash)
            .cloned();
        let raw = match pending {
            Some(value) => Some(value),
            None => self.db.get(key(b'n', hash.as_slice()))?,
        };
        if raw.as_ref().is_some_and(|raw| keccak256(raw) != hash) {
            return Err(invalid("persisted state root mismatch: trie node hash"));
        }
        if raw.is_some() {
            if let Some(reads) = &self.reads {
                let mut reads = reads
                    .lock()
                    .map_err(|_| invalid("trie mark lock poisoned"))?;
                if reads.len() >= 2_000_000 && !reads.contains(&hash) {
                    return Err(invalid("state pruning mark budget exceeded"));
                }
                reads.insert(hash);
            }
        }
        Ok(raw)
    }
    fn insert(&self, hash: &[u8], value: Vec<u8>) -> Result<()> {
        if hash.len() != 32 || keccak256(&value).as_slice() != hash {
            return Err(invalid("invalid staged trie node"));
        }
        self.nodes
            .lock()
            .map_err(|_| invalid("trie staging lock poisoned"))?
            .insert(B256::from_slice(hash), value);
        Ok(())
    }
    // Content-addressed nodes can be shared by other storage tries and historical roots.
    // Never apply the library's local node deletion list without global reachability analysis.
    fn remove(&self, _hash: &[u8]) -> Result<()> {
        Ok(())
    }
    fn flush(&self) -> Result<()> {
        Ok(())
    }
}

pub(crate) struct StateChanges {
    pub root: B256,
    pub nodes: BTreeMap<B256, Vec<u8>>,
    pub codes: BTreeMap<B256, Vec<u8>>,
    pub addresses: BTreeMap<B256, Address>,
    pub slots: BTreeMap<B256, U256>,
    pub account_delta: i64,
}
struct Delta {
    original_exists: bool,
    account: Option<StateAccount>,
    storage: BTreeMap<U256, U256>,
    dirty: bool,
}

pub(crate) struct StateView<'a> {
    store: &'a Store,
    root: B256,
    trie: Arc<TrieDb>,
    accounts: BTreeMap<Address, Delta>,
    codes: BTreeMap<B256, Vec<u8>>,
}
impl<'a> StateView<'a> {
    pub(crate) fn new(store: &'a Store, root: B256) -> Self {
        Self {
            store,
            root,
            trie: TrieDb::new(store.db.clone()),
            accounts: BTreeMap::new(),
            codes: BTreeMap::new(),
        }
    }
    fn load(&mut self, address: Address) -> Result<&mut Delta> {
        if !self.accounts.contains_key(&address) {
            let account = self.store.account_info(self.root, address)?;
            self.accounts.insert(
                address,
                Delta {
                    original_exists: account.is_some(),
                    account,
                    storage: BTreeMap::new(),
                    dirty: false,
                },
            );
        }
        self.accounts
            .get_mut(&address)
            .ok_or_else(|| invalid("state overlay account missing"))
    }
    /// Read-only simulation overlay only; never changes the persisted account nonce.
    pub(crate) fn simulation_nonce(&mut self, address: Address, nonce: u64) -> Result<()> {
        self.load(address)?
            .account
            .get_or_insert_with(StateAccount::default)
            .nonce = nonce;
        Ok(())
    }
    pub(crate) fn apply(&mut self, changes: EvmState) -> Result<()> {
        for (address, change) in changes {
            if !change.is_touched() {
                continue;
            }
            let created = change.is_created();
            let dead = change.is_selfdestructed() || change.is_empty();
            let delta = self.load(address)?;
            delta.dirty = true;
            if dead {
                delta.account = None;
                delta.storage.clear();
                continue;
            }
            if created {
                delta.storage.clear();
            }
            let account = delta.account.get_or_insert_with(StateAccount::default);
            if created {
                account.storage_root = empty_root();
            }
            account.nonce = change.info.nonce;
            account.balance = change.info.balance;
            if let Some(code) = change
                .info
                .code
                .filter(|_| change.info.code_hash != account.code_hash)
            {
                let code = code.original_bytes().to_vec();
                let hash = keccak256(&code);
                account.code_hash = hash;
                if !code.is_empty() {
                    self.codes.insert(hash, code);
                }
            }
            // Reborrow after the code cache update.
            let delta = self.load(address)?;
            for (slot, value) in change.storage {
                delta.storage.insert(slot, value.present_value);
            }
        }
        Ok(())
    }
    pub(crate) fn finish(self) -> Result<StateChanges> {
        let mut addresses = BTreeMap::new();
        let mut slots = BTreeMap::new();
        let mut account_delta = 0;
        let mut world = self.trie.open(self.root)?;
        let mut changed = false;
        for (address, delta) in self.accounts {
            if !delta.dirty {
                continue;
            }
            changed = true;
            let hash = keccak256(address);
            addresses.insert(hash, address);
            account_delta += i64::from(delta.account.is_some()) - i64::from(delta.original_exists);
            if let Some(mut account) = delta.account {
                if !delta.storage.is_empty() {
                    let mut storage = self.trie.open(account.storage_root)?;
                    for (slot, value) in delta.storage {
                        let hash = keccak256(slot.to_be_bytes::<32>());
                        slots.insert(hash, slot);
                        if value == U256::ZERO {
                            storage.remove(hash.as_slice()).map_err(trie_error)?;
                        } else {
                            storage
                                .insert(hash.as_slice(), &r::uint(value))
                                .map_err(trie_error)?;
                        }
                    }
                    account.storage_root = storage.root_hash().map_err(trie_error)?;
                }
                world
                    .insert(hash.as_slice(), &account.encode())
                    .map_err(trie_error)?;
            } else {
                world.remove(hash.as_slice()).map_err(trie_error)?;
            }
        }
        let root = if changed {
            world.root_hash().map_err(trie_error)?
        } else {
            self.root
        };
        let nodes = self
            .trie
            .nodes
            .lock()
            .map_err(|_| invalid("trie staging lock poisoned"))?
            .clone();
        Ok(StateChanges {
            root,
            nodes,
            codes: self.codes,
            addresses,
            slots,
            account_delta,
        })
    }
    pub(crate) fn allocation(
        store: &'a Store,
        alloc: &BTreeMap<Address, Account>,
    ) -> Result<StateChanges> {
        let mut view = Self::new(store, empty_root());
        for (address, account) in alloc {
            let code_hash = keccak256(&account.code);
            if !account.code.is_empty() {
                view.codes.insert(code_hash, account.code.clone());
            }
            view.accounts.insert(
                *address,
                Delta {
                    original_exists: false,
                    account: Some(StateAccount {
                        nonce: account.nonce,
                        balance: account.balance,
                        storage_root: empty_root(),
                        code_hash,
                    }),
                    storage: account.storage.clone(),
                    dirty: true,
                },
            );
        }
        view.finish()
    }
}
impl Database for StateView<'_> {
    type Error = Error;
    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>> {
        Ok(self.load(address)?.account.as_ref().map(|a| AccountInfo {
            nonce: a.nonce,
            balance: a.balance,
            code_hash: a.code_hash,
            code: None,
        }))
    }
    fn code_by_hash(&mut self, hash: B256) -> Result<Bytecode> {
        let bytes = match self.codes.get(&hash) {
            Some(bytes) => bytes.clone(),
            None => self.store.code(hash)?,
        };
        Ok(Bytecode::new_raw(bytes.into()))
    }
    fn storage(&mut self, address: Address, slot: U256) -> Result<U256> {
        let delta = self.load(address)?;
        if let Some(value) = delta.storage.get(&slot) {
            return Ok(*value);
        }
        let Some(account) = &delta.account else {
            return Ok(U256::ZERO);
        };
        let root = account.storage_root;
        self.store.storage_at(root, slot)
    }
    fn block_hash(&mut self, number: u64) -> Result<B256> {
        self.store.block(number)?.header.hash().map_err(Error::from)
    }
}

impl Store {
    /// Mark every retained account/storage trie before deleting any obsolete state nodes.
    /// The caller holds the chain's exclusive state lock for the entire operation.
    pub(crate) fn prune_state(&self, state_roots: &[B256]) -> Result<serde_json::Value> {
        let tracking = Arc::new(TrieDb {
            db: self.db.clone(),
            nodes: Mutex::new(BTreeMap::new()),
            reads: Some(Mutex::new(BTreeSet::new())),
        });
        let mut roots = BTreeSet::new();
        let mut accounts = 0u64;
        if state_roots.is_empty() {
            return Err(invalid("no retained state roots"));
        }
        for root in state_roots {
            let mut account_leaves = Vec::new();
            for item in tracking.open(*root)?.iter() {
                let (hashed, raw) = item.map_err(trie_error)?;
                let account = StateAccount::decode(&raw)?;
                // Missing code is a state corruption too; abort before sweeping anything.
                self.code(account.code_hash)?;
                roots.insert(account.storage_root);
                accounts += 1;
                account_leaves.push((hashed, raw));
            }
            if qtsos_protocol::block::trie_root(account_leaves) != *root {
                return Err(invalid("state pruning account traversal root mismatch"));
            }
        }
        for storage_root in roots {
            let mut leaves = Vec::new();
            for item in tracking.open(storage_root)?.iter() {
                let (hashed, raw) = item.map_err(trie_error)?;
                if r::decode(&raw)?.uint()? == U256::ZERO {
                    return Err(invalid("zero leaf in storage trie"));
                }
                leaves.push((hashed, raw));
            }
            if qtsos_protocol::block::trie_root(leaves) != storage_root {
                return Err(invalid("state pruning storage traversal root mismatch"));
            }
        }
        let retained = tracking
            .reads
            .as_ref()
            .ok_or_else(|| invalid("missing mark set"))?
            .lock()
            .map_err(|_| invalid("trie mark lock poisoned"))?;
        let mut deleted = 0u64;
        let mut batch = rocksdb::WriteBatch::default();
        for row in self.db.iterator(rocksdb::IteratorMode::From(
            b"n",
            rocksdb::Direction::Forward,
        )) {
            let (key, _) = row?;
            if key.first() != Some(&b'n') {
                break;
            }
            if key.len() != 33 {
                return Err(invalid("invalid trie node key during pruning"));
            }
            if !retained.contains(&B256::from_slice(&key[1..])) {
                batch.delete(key);
                deleted += 1;
                if deleted.is_multiple_of(4096) {
                    self.db.write(std::mem::take(&mut batch))?;
                }
            }
        }
        // A crash during sweeping only removes nodes outside the immutable retained root set.
        let mut options = rocksdb::WriteOptions::default();
        options.set_sync(true);
        self.db.write_opt(batch, &options)?;
        self.db.flush_wal(true)?;
        self.db.flush()?;
        self.db.compact_range(Some(b"n"), Some(b"o"));
        for root in state_roots {
            self.validate_root(*root)?;
        }
        Ok(
            serde_json::json!({"stateRoots":state_roots,"accountsAcrossRoots":accounts,"retainedNodes":retained.len(),"deletedNodes":deleted,"fullStateRootRebuilt":true,"historicalStateNodesPruned":true,"blocksAndReceiptsRetained":true}),
        )
    }
    pub(crate) fn account_info(
        &self,
        root: B256,
        address: Address,
    ) -> Result<Option<StateAccount>> {
        TrieDb::new(self.db.clone())
            .open(root)?
            .get(keccak256(address).as_slice())
            .map_err(trie_error)?
            .map(|raw| StateAccount::decode(&raw))
            .transpose()
    }
    pub(crate) fn code(&self, hash: B256) -> Result<Vec<u8>> {
        if hash == keccak256([]) {
            return Ok(Vec::new());
        }
        let raw = self
            .db
            .get(key(b'c', hash.as_slice()))?
            .ok_or_else(|| invalid("contract code missing"))?;
        if keccak256(&raw) != hash {
            return Err(invalid("contract code hash mismatch"));
        }
        Ok(raw)
    }
    pub(crate) fn storage_at(&self, root: B256, slot: U256) -> Result<U256> {
        let raw = TrieDb::new(self.db.clone())
            .open(root)?
            .get(keccak256(slot.to_be_bytes::<32>()).as_slice())
            .map_err(trie_error)?;
        raw.map(|raw| Ok(r::decode(&raw)?.uint()?))
            .transpose()
            .map(|value| value.unwrap_or_default())
    }
    pub(crate) fn account(&self, root: B256, address: Address) -> Result<Option<Account>> {
        let Some(info) = self.account_info(root, address)? else {
            return Ok(None);
        };
        let mut storage = BTreeMap::new();
        for row in TrieDb::new(self.db.clone()).open(info.storage_root)?.iter() {
            let (hashed, raw) = row.map_err(trie_error)?;
            let preimage = self
                .db
                .get(key(b's', &hashed))?
                .ok_or_else(|| invalid("storage key preimage missing"))?;
            if preimage.len() != 32 || keccak256(&preimage).as_slice() != hashed {
                return Err(invalid("invalid storage key preimage"));
            }
            storage.insert(U256::from_be_slice(&preimage), r::decode(&raw)?.uint()?);
        }
        Ok(Some(Account {
            nonce: info.nonce,
            balance: info.balance,
            code: self.code(info.code_hash)?,
            storage,
        }))
    }
    pub(crate) fn export_state(&self, root: B256) -> Result<BTreeMap<Address, Account>> {
        let mut accounts = BTreeMap::new();
        for row in TrieDb::new(self.db.clone()).open(root)?.iter() {
            let (hashed, _) = row.map_err(trie_error)?;
            let preimage = self
                .db
                .get(key(b'p', &hashed))?
                .ok_or_else(|| invalid("address preimage missing"))?;
            if preimage.len() != 20 || keccak256(&preimage).as_slice() != hashed {
                return Err(invalid("invalid address preimage"));
            }
            let address = Address::from_slice(&preimage);
            accounts.insert(
                address,
                self.account(root, address)?
                    .ok_or_else(|| invalid("account disappeared during export"))?,
            );
        }
        Ok(accounts)
    }
    pub(crate) fn validate_root(&self, root: B256) -> Result<()> {
        TrieDb::new(self.db.clone()).open(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{
        state::{state_root, WorldState},
        store::Metadata,
        test_support, Chain,
    };
    use qtsos_protocol::{Block, ChainSpec, QbftVerifier};
    use revm::primitives::{Account as EvmAccount, EvmStorageSlot};

    #[test]
    fn incremental_updates_match_full_roots_and_preserve_shared_storage_nodes() {
        let keys = test_support::keys(1);
        let mut allocation = serde_json::Map::new();
        for n in 1..=512u64 {
            let address = Address::from_word(B256::from(U256::from(n).to_be_bytes::<32>()));
            allocation.insert(address.to_string(), serde_json::json!({"balance":"1000000","nonce":"0x1","storage":{"0x0":"0x7","0x1":"0x8"}}));
        }
        let spec =
            ChainSpec::from_json(&test_support::genesis_json(&keys, allocation.into(), 30000))
                .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let chain = Chain::open(directory.path(), spec.clone()).unwrap();
        let mut expected = WorldState {
            accounts: spec.alloc.clone(),
            ..Default::default()
        };
        let genesis = chain.block(0).unwrap();
        let mut meta = chain.metadata.clone();
        let old_root = meta.state_root;
        for n in 0..80u64 {
            let address = Address::from_word(B256::from(U256::from(n % 7 + 1).to_be_bytes::<32>()));
            let mut change = EvmAccount::from(AccountInfo {
                nonce: 1,
                balance: U256::from(1_000_000 + n),
                ..Default::default()
            });
            change.mark_touch();
            let slot = U256::from(n % 4);
            change.storage.insert(
                slot,
                EvmStorageSlot::new_changed(
                    U256::ZERO,
                    if n % 3 == 0 {
                        U256::ZERO
                    } else {
                        U256::from(n + 1)
                    },
                ),
            );
            let changes = [(address, change)].into_iter().collect::<EvmState>();
            expected.apply(changes.clone());
            let mut view = StateView::new(&chain.store, meta.state_root);
            view.apply(changes).unwrap();
            let update = view.finish().unwrap();
            assert_eq!(update.root, state_root(&expected.accounts));
            assert!(
                update.nodes.len() < 40,
                "update should only write affected trie paths"
            );
            meta.state_root = update.root;
            chain.store.commit(&update, &genesis, &[], &meta).unwrap();
        }
        assert_eq!(
            chain.store.export_state(meta.state_root).unwrap(),
            expected.accounts
        );
        assert_eq!(chain.store.export_state(old_root).unwrap(), spec.alloc);
        let unchanged = StateView::new(&chain.store, meta.state_root)
            .finish()
            .unwrap();
        assert_eq!(unchanged.root, meta.state_root);
        assert!(unchanged.nodes.is_empty() && unchanged.codes.is_empty());
        let report = chain.store.prune_state(&[meta.state_root]).unwrap();
        assert!(report["deletedNodes"].as_u64().unwrap() > 0);
        assert_eq!(
            chain.store.export_state(meta.state_root).unwrap(),
            expected.accounts
        );
        assert!(chain.store.export_state(old_root).is_err());
        let again = chain.store.prune_state(&[meta.state_root]).unwrap();
        assert_eq!(again["deletedNodes"], 0);
    }

    #[test]
    fn explicit_v1_migration_preserves_history_and_checkpoint_and_rejects_bad_source() {
        let keys = test_support::keys(1);
        let sender = test_support::address(&keys[0]);
        let spec = ChainSpec::from_json(&test_support::genesis_json(
            &keys,
            serde_json::json!({sender.to_string():{"balance":"12345","storage":{"0x1":"0x2"}}}),
            30000,
        ))
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        assert!(Chain::migrate(
            root.path().join("missing"),
            spec.clone(),
            root.path().join("missing-backup")
        )
        .is_err());
        assert!(!root.path().join("missing").exists());
        let source = root.path().join("source");
        let backup = root.path().join("backup");
        let (store, _) = Store::open(&source, &spec).unwrap();
        let verifier = QbftVerifier::new(spec.clone()).unwrap();
        let mut meta = Metadata::genesis(&spec, verifier.snapshot.clone()).unwrap();
        meta.version = 1;
        let genesis = Block::decode(&r::list(&[
            spec.genesis.raw.clone(),
            r::list(&[]),
            r::list(&[]),
        ]))
        .unwrap();
        let mut batch = rocksdb::WriteBatch::default();
        for (address, account) in &spec.alloc {
            let mut key = vec![b'a'];
            key.extend(address.as_slice());
            batch.put(key, crate::state::encode_account(account));
        }
        let mut block_key = vec![b'b'];
        block_key.extend(0u64.to_be_bytes());
        batch.put(block_key, &genesis.raw);
        let mut receipt_key = vec![b'r'];
        receipt_key.extend(0u64.to_be_bytes());
        batch.put(receipt_key, r::list(&[]));
        batch.put(b"qtsos:metadata", serde_json::to_vec(&meta).unwrap());
        store.db.write(batch).unwrap();
        drop(store);
        assert!(Chain::open(&source, spec.clone())
            .err()
            .unwrap()
            .to_string()
            .contains("explicit migration"));
        Chain::migrate(&source, spec.clone(), &backup).unwrap();
        let migrated = Chain::open(&source, spec.clone()).unwrap();
        assert_eq!(migrated.info().unwrap().schema_version, 2);
        assert_eq!(
            migrated
                .store
                .export_state(migrated.head.state_root)
                .unwrap(),
            spec.alloc
        );
        migrated.audit().unwrap();
        drop(migrated);
        let db =
            DB::open_for_read_only(&rocksdb::Options::default(), backup.join("chain.db"), false)
                .unwrap();
        let metadata: Metadata =
            serde_json::from_slice(&db.get(b"qtsos:metadata").unwrap().unwrap()).unwrap();
        assert_eq!(metadata.version, 1);
        assert_eq!(metadata.state_root, spec.genesis.state_root);
        drop(db);
        // Restore the old database and damage its only account before attempting migration.
        let bad = root.path().join("bad");
        std::fs::create_dir(&bad).unwrap();
        let (backup_store, _) = Store::open(&backup, &spec).unwrap();
        rocksdb::checkpoint::Checkpoint::new(&*backup_store.db)
            .unwrap()
            .create_checkpoint(bad.join("chain.db"))
            .unwrap();
        drop(backup_store);
        let db = DB::open_default(bad.join("chain.db")).unwrap();
        let mut key = vec![b'a'];
        key.extend(sender.as_slice());
        db.delete(key).unwrap();
        drop(db);
        assert!(Chain::migrate(&bad, spec, root.path().join("bad-backup")).is_err());
        assert!(!root.path().join("bad-backup").exists());
    }

    #[test]
    fn pruning_and_queries_reject_missing_current_objects_without_deleting_garbage() {
        let keys = test_support::keys(5);
        let sender = test_support::address(&keys[0]);
        let contract = Address::with_last_byte(0x60);
        let spec = ChainSpec::from_json(&test_support::genesis_json(
            &keys,
            serde_json::json!({sender.to_string():{"balance":"123"},test_support::address(&keys[1]).to_string():{"balance":"456"},contract.to_string():{"nonce":"0x1","code":"0x600000"}}),
            30000,
        ))
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        let chain = Chain::open(root.path(), spec).unwrap();
        let garbage = keccak256([0xc0]);
        let garbage_key = key(b'n', garbage.as_slice());
        chain.store.db.put(&garbage_key, [0xc0]).unwrap();
        let root_key = key(b'n', chain.head.state_root.as_slice());
        let root_raw = chain.store.db.get(&root_key).unwrap().unwrap();
        chain.store.db.delete(&root_key).unwrap();
        assert!(chain.prune_state().is_err());
        assert_eq!(chain.store.db.get(&garbage_key).unwrap(), Some(vec![0xc0]));
        chain.store.db.put(root_key, root_raw).unwrap();
        let tracking = Arc::new(TrieDb {
            db: chain.store.db.clone(),
            nodes: Mutex::new(BTreeMap::new()),
            reads: Some(Mutex::new(BTreeSet::new())),
        });
        tracking
            .open(chain.head.state_root)
            .unwrap()
            .get(keccak256(sender).as_slice())
            .unwrap()
            .unwrap();
        let child = *tracking
            .reads
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .iter()
            .find(|hash| **hash != chain.head.state_root)
            .unwrap();
        let child_key = key(b'n', child.as_slice());
        let child_raw = chain.store.db.get(&child_key).unwrap().unwrap();
        chain.store.db.delete(&child_key).unwrap();
        assert!(
            chain.account_info(sender).is_err(),
            "a missing child is never an empty account"
        );
        assert!(chain.prune_state().is_err());
        chain.store.db.put(&child_key, [0x80]).unwrap();
        assert!(
            chain.account_info(sender).is_err(),
            "corrupt content cannot silently become zero balance"
        );
        chain.store.db.put(child_key, child_raw).unwrap();
        assert_eq!(chain.code(contract).unwrap(), [0x60, 0, 0]);
        chain
            .store
            .db
            .delete(key(b'c', keccak256([0x60, 0, 0]).as_slice()))
            .unwrap();
        assert!(chain.code(contract).is_err());
        assert!(chain
            .call(&crate::CallRequest {
                from: Address::ZERO,
                to: Some(contract),
                value: U256::ZERO,
                input: Vec::new(),
                gas: 100000,
                gas_price: None,
                priority_fee: None,
                access_list: Vec::new()
            })
            .is_err());
        assert!(chain.prune_state().is_err());
        assert_eq!(chain.store.db.get(&garbage_key).unwrap(), Some(vec![0xc0]));
    }
}
