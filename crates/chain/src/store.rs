use crate::{
    invalid,
    state::{decode_account, WorldState},
    trie_state::{key as state_key, StateChanges, StateView},
    Error, Result,
};
use qtsos_protocol::{
    keccak256, safe_rlp as r, Address, Block, ChainSpec, ValidatorSnapshot, B256,
};
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const META: &[u8] = b"qtsos:metadata";
const FORMAT: &str = "QTSOS_CHAIN";
const VERSION: u32 = 2;
const INDEX_VERSION: &[u8] = b"qtsos:index-version";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct HistoryPolicy {
    pub window: u64,
    pub earliest: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Metadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_registry: Option<String>,
    pub format: String,
    pub version: u32,
    pub chain_id: u64,
    pub genesis_hash: B256,
    pub rules_hash: B256,
    pub head_number: u64,
    pub head_hash: B256,
    pub state_root: B256,
    pub validators: ValidatorSnapshot,
    #[serde(default)]
    pub account_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_history: Option<HistoryPolicy>,
}

fn rules_hash(spec: &ChainSpec) -> Result<B256> {
    Ok(keccak256(r::list(&[
        r::bytes(
            if spec
                .hybrid
                .as_ref()
                .is_some_and(|p| p.consensus_activation_height.is_some())
            {
                b"qtsos-london-shieldbft-hybrid-consensus-v1"
            } else if spec.hybrid.is_some() {
                b"qtsos-london-shieldbft-hybrid-v1"
            } else {
                b"qtsos-london-qbft-v1"
            },
        ),
        r::number(spec.chain_id),
        r::bytes(spec.genesis.hash()?.as_slice()),
        r::number(spec.block_period),
        r::number(spec.epoch_length),
        r::number(spec.contract_size_limit as u64),
        r::bytes(
            &spec
                .mining_beneficiary
                .map(|a| a.to_vec())
                .unwrap_or_default(),
        ),
    ])))
}

impl Metadata {
    pub fn genesis(spec: &ChainSpec, validators: ValidatorSnapshot) -> Result<Self> {
        let hash = spec.genesis.hash()?;
        let hybrid_registry = if let Some(registry) = crate::auth::genesis_registry(spec)? {
            Some(
                String::from_utf8(registry.to_json()?)
                    .map_err(|_| invalid("registry JSON encoding failed"))?,
            )
        } else {
            None
        };
        Ok(Self {
            hybrid_registry,
            format: FORMAT.into(),
            version: if spec
                .hybrid
                .as_ref()
                .is_some_and(|p| p.consensus_activation_height.is_some())
            {
                6
            } else if spec.hybrid.is_some() {
                4
            } else {
                VERSION
            },
            chain_id: spec.chain_id,
            genesis_hash: hash,
            rules_hash: rules_hash(spec)?,
            head_number: 0,
            head_hash: hash,
            state_root: spec.genesis.state_root,
            validators,
            account_count: spec.alloc.len() as u64,
            state_history: None,
        })
    }
    fn validate(&self, spec: &ChainSpec) -> Result<()> {
        if self.format != FORMAT
            || !matches!(self.version, 1..=7)
            || ((self.version >= 4) != spec.hybrid.is_some())
            || ((self.version >= 6)
                != spec
                    .hybrid
                    .as_ref()
                    .is_some_and(|p| p.consensus_activation_height.is_some()))
        {
            return Err(invalid(
                "unknown QTSOS database format/version; no automatic migration",
            ));
        }
        match (&self.state_history, self.version) {
            (None, 1 | 2 | 4 | 6) => {}
            (Some(policy), 3 | 5 | 7)
                if (2..=crate::MAX_HISTORY_WINDOW).contains(&policy.window)
                    && policy.earliest <= self.head_number
                    && policy.earliest >= self.head_number.saturating_sub(policy.window - 1) => {}
            _ => return Err(invalid("invalid state history metadata/version")),
        }
        crate::auth::checkpoint(spec, &self.hybrid_registry)?;
        if self.chain_id != spec.chain_id
            || self.genesis_hash != spec.genesis.hash()?
            || self.rules_hash != rules_hash(spec)?
        {
            return Err(invalid(
                "QTSOS database chain identity or execution rules mismatch",
            ));
        }
        Ok(())
    }
}

pub(crate) struct Store {
    pub(crate) db: Arc<DB>,
}

fn numbered(prefix: u8, number: u64) -> Vec<u8> {
    let mut key = vec![prefix];
    key.extend(number.to_be_bytes());
    key
}
fn hashed(prefix: u8, hash: B256) -> Vec<u8> {
    let mut key = vec![prefix];
    key.extend(hash.as_slice());
    key
}
fn index_block(batch: &mut WriteBatch, block: &Block) -> Result<()> {
    batch.put(
        hashed(b'h', block.header.hash()?),
        r::number(block.header.number),
    );
    for (index, raw) in block.transactions.iter().enumerate() {
        batch.put(
            hashed(b't', keccak256(raw)),
            r::list(&[r::number(block.header.number), r::number(index as u64)]),
        );
    }
    Ok(())
}

fn guard_directory(root: &Path) -> Result<()> {
    let mut existing = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    while !existing.exists() {
        existing = existing
            .parent()
            .ok_or_else(|| invalid("chain directory has no existing ancestor"))?
            .to_path_buf();
    }
    let canonical = existing.canonicalize()?;
    let target = root.canonicalize().ok();
    for ancestor in canonical.ancestors() {
        if ancestor.join("DATABASE_METADATA.json").exists() || ancestor.join("CURRENT").exists() {
            return Err(invalid(
                "QTSOS chain directory must be separate from source RocksDB directories",
            ));
        }
        if ancestor.join("chain.db").exists() && target.as_deref() != Some(ancestor) {
            return Err(invalid(
                "QTSOS databases cannot be nested inside another QTSOS chain directory",
            ));
        }
    }
    if root.is_dir() {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if entry.file_name() != "chain.db"
                || entry.file_type()?.is_symlink()
                || !entry.file_type()?.is_dir()
            {
                return Err(invalid(
                    "refusing to initialize QTSOS in a nonempty/unrecognized directory",
                ));
            }
        }
    } else if root.exists() {
        return Err(invalid("chain directory must be a directory"));
    }
    Ok(())
}

impl Store {
    pub fn update_metadata(&self, meta: &Metadata) -> Result<()> {
        let mut options = WriteOptions::default();
        options.set_sync(true);
        self.db.put_opt(META, serde_json::to_vec(meta)?, &options)?;
        Ok(())
    }

    pub fn ensure_indexes(&self, height: u64) -> Result<()> {
        if let Some(version) = self.db.get(INDEX_VERSION)? {
            if version != [1] {
                return Err(invalid("unsupported QTSOS lookup index version"));
            }
            return Ok(());
        }
        // Derived indexes can be rebuilt after interruption; publish completion only after all rows.
        for number in 0..=height {
            let mut batch = WriteBatch::default();
            index_block(&mut batch, &self.block(number)?)?;
            self.db.write(batch)?;
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        self.db.put_opt(INDEX_VERSION, [1], &options)?;
        Ok(())
    }
    pub fn block_number(&self, hash: B256) -> Result<Option<u64>> {
        self.db
            .get(hashed(b'h', hash))?
            .map(|raw| Ok(r::decode(&raw)?.u64()?))
            .transpose()
    }
    pub fn transaction_location(&self, hash: B256) -> Result<Option<(u64, usize)>> {
        let Some(raw) = self.db.get(hashed(b't', hash))? else {
            return Ok(None);
        };
        let root = r::decode(&raw)?;
        let parts = root.list()?;
        if parts.len() != 2 {
            return Err(invalid("invalid transaction lookup index"));
        }
        let index =
            usize::try_from(parts[1].u64()?).map_err(|_| invalid("transaction index overflow"))?;
        Ok(Some((parts[0].u64()?, index)))
    }
    pub fn open(root: &Path, spec: &ChainSpec) -> Result<(Self, Option<Metadata>)> {
        guard_directory(root)?;
        let path: PathBuf = root.join("chain.db");
        let exists = path.exists();
        let mut options = Options::default();
        options.create_if_missing(!exists);
        // Validate ownership and identity read-only before opening any existing database for writing.
        let metadata = if exists {
            let logs = tempfile::tempdir()?;
            let mut read_options = Options::default();
            read_options.set_db_log_dir(logs.path());
            let db = DB::open_for_read_only(&read_options, &path, false)?;
            let raw = db.get(META)?.ok_or_else(|| {
                invalid("missing QTSOS metadata; database ownership cannot be established")
            })?;
            let meta: Metadata = serde_json::from_slice(&raw)?;
            meta.validate(spec)?;
            Some(meta)
        } else {
            None
        };
        fs::create_dir_all(root)?;
        options.set_write_buffer_size(32 * 1024 * 1024);
        options.set_max_write_buffer_number(2);
        options.set_max_open_files(256);
        let mut table = rocksdb::BlockBasedOptions::default();
        table.set_block_cache(&rocksdb::Cache::new_lru_cache(64 * 1024 * 1024));
        table.set_bloom_filter(10.0, false);
        options.set_block_based_table_factory(&table);
        let db = DB::open(&options, &path)?;
        // Re-read under the exclusive RocksDB writer lock: another initializer may have won the race.
        let locked = db
            .get(META)?
            .map(|raw| serde_json::from_slice::<Metadata>(&raw))
            .transpose()?;
        if let Some(meta) = &locked {
            meta.validate(spec)?;
        }
        if metadata.is_some() && locked.is_none() {
            return Err(invalid("QTSOS metadata disappeared while opening database"));
        }
        Ok((Self { db: Arc::new(db) }, locked))
    }
    pub fn load_state(&self, height: u64) -> Result<WorldState> {
        let mut accounts = BTreeMap::new();
        for row in self
            .db
            .iterator(IteratorMode::From(b"a", rocksdb::Direction::Forward))
        {
            let (key, value) = row?;
            if key.first() != Some(&b'a') {
                break;
            }
            if key.first() == Some(&b'a') {
                if key.len() != 21 {
                    return Err(invalid("invalid QTSOS account key"));
                }
                accounts.insert(Address::from_slice(&key[1..]), decode_account(&value)?);
            }
        }
        let mut block_hashes = BTreeMap::new();
        for number in height.saturating_sub(255)..=height {
            block_hashes.insert(number, self.block(number)?.header.hash()?);
        }
        Ok(WorldState {
            accounts,
            block_hashes,
        })
    }
    pub fn block(&self, number: u64) -> Result<Block> {
        let raw = self
            .db
            .get(numbered(b'b', number))?
            .ok_or_else(|| invalid(format!("QTSOS block {number} missing")))?;
        Ok(Block::decode(&raw)?)
    }
    pub fn receipts(&self, number: u64) -> Result<Vec<Vec<u8>>> {
        let raw = self
            .db
            .get(numbered(b'r', number))?
            .ok_or_else(|| invalid(format!("QTSOS receipts {number} missing")))?;
        let root = r::decode(&raw)?;
        root.list()?
            .iter()
            .map(|item| {
                Ok(if item.is_list() {
                    item.raw.to_vec()
                } else {
                    item.bytes()?.to_vec()
                })
            })
            .collect()
    }
    pub fn commit(
        &self,
        changes: &StateChanges,
        block: &Block,
        receipts: &[Vec<u8>],
        meta: &Metadata,
    ) -> Result<()> {
        let mut batch = WriteBatch::default();
        Self::state_batch(&mut batch, changes);
        batch.put(numbered(b'b', block.header.number), &block.raw);
        index_block(&mut batch, block)?;
        batch.put(
            numbered(b'r', block.header.number),
            r::list(
                &receipts
                    .iter()
                    .map(|receipt| {
                        if matches!(receipt.first(), Some(1 | 2)) {
                            r::bytes(receipt)
                        } else {
                            receipt.clone()
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
        );
        batch.put(META, serde_json::to_vec(meta)?);
        let mut options = WriteOptions::default();
        options.set_sync(true);
        options.disable_wal(false);
        self.db.write_opt(batch, &options).map_err(Error::from)
    }
    fn state_batch(batch: &mut WriteBatch, changes: &StateChanges) {
        for (hash, raw) in &changes.nodes {
            batch.put(state_key(b'n', hash.as_slice()), raw);
        }
        for (hash, raw) in &changes.codes {
            batch.put(state_key(b'c', hash.as_slice()), raw);
        }
        for (hash, address) in &changes.addresses {
            batch.put(state_key(b'p', hash.as_slice()), address.as_slice());
        }
        for (hash, slot) in &changes.slots {
            batch.put(state_key(b's', hash.as_slice()), slot.to_be_bytes::<32>());
        }
    }
    pub(crate) fn migrate(&self, meta: &mut Metadata, backup_root: &Path) -> Result<()> {
        if meta.version != 1 {
            return Err(invalid("migration requires a v1 database"));
        }
        if backup_root.exists() {
            return Err(invalid("migration backup destination must not exist"));
        }
        let parent = backup_root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let backup_target = parent.canonicalize()?.join(
            backup_root
                .file_name()
                .ok_or_else(|| invalid("invalid backup directory"))?,
        );
        if backup_target.starts_with(
            self.db
                .path()
                .parent()
                .ok_or_else(|| invalid("invalid database path"))?
                .canonicalize()?,
        ) {
            return Err(invalid(
                "migration backup must be outside the source chain directory",
            ));
        }
        let state = self.load_state(meta.head_number)?;
        if crate::state::state_root(&state.accounts) != meta.state_root {
            return Err(invalid(
                "QTSOS persisted state root mismatch before migration",
            ));
        }
        // Checkpoint preserves the original physical database before publishing any format change.
        fs::create_dir_all(backup_root)?;
        rocksdb::checkpoint::Checkpoint::new(&self.db)?
            .create_checkpoint(backup_root.join("chain.db"))?;
        let changes = StateView::allocation(self, &state.accounts)?;
        if changes.root != meta.state_root {
            return Err(invalid("incremental trie differs from legacy state root"));
        }
        let mut next = meta.clone();
        next.version = VERSION;
        next.account_count = state.accounts.len() as u64;
        let mut batch = WriteBatch::default();
        Self::state_batch(&mut batch, &changes);
        batch.put(META, serde_json::to_vec(&next)?);
        let mut options = WriteOptions::default();
        options.set_sync(true);
        self.db.write_opt(batch, &options)?;
        *meta = next;
        Ok(())
    }
}
