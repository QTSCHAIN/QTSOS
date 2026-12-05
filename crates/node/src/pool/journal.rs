//! Per-transaction synchronous WAL; replacements and removals use atomic batches.
use crate::{error, Result};
use qtsos_chain::Chain;
use qtsos_protocol::auth::HybridEnvelope;
use qtsos_protocol::{keccak256, B256};
use rocksdb::{IteratorMode, Options, WriteBatch, WriteOptions, DB};
use std::{fs, path::Path};

pub(super) const MAX_TRANSACTIONS: usize = 65_536;
pub(super) const MAX_BYTES: usize = 256 * 1024 * 1024;
pub(super) const MAX_TRANSACTION_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct Stored {
    pub hybrid: Option<HybridEnvelope>,
    pub hash: B256,
    pub timestamp_ms: u64,
    pub raw: Vec<u8>,
}
pub(super) struct Journal {
    hybrid: bool,
    db: DB,
    poisoned: bool,
}
fn key(hash: B256) -> [u8; 33] {
    let mut key = [b't'; 33];
    key[1..].copy_from_slice(hash.as_slice());
    key
}
fn witness_key(hash: B256) -> [u8; 33] {
    let mut out = key(hash);
    out[0] = b'w';
    out
}
impl Journal {
    pub fn open(root: &Path, chain: &Chain) -> Result<Self> {
        let hybrid = chain.spec().hybrid.is_some();
        let identity = serde_json::json!({"format":if hybrid{"QTSOS_TXPOOL_HYBRID_V1"}else{"QTSOS_TXPOOL_V1"},
            "chainId":chain.chain_id(),"genesisHash":chain.genesis_hash()?});
        if root.exists() {
            if !fs::symlink_metadata(root)?.file_type().is_dir() {
                return Err(error("pool journal must be a real directory"));
            }
            let marker = root.join("identity.json");
            if marker.exists() {
                if !fs::symlink_metadata(&marker)?.file_type().is_file()
                    || serde_json::from_slice::<serde_json::Value>(&crate::read_bounded(
                        &marker, 4096,
                    )?)? != identity
                {
                    return Err(error("pool journal chain/format identity mismatch"));
                }
            } else if fs::read_dir(root)?.next().is_some() {
                return Err(error("refusing foreign pool journal directory"));
            }
        } else {
            fs::create_dir_all(root)?;
        }
        let marker = root.join("identity.json");
        if !marker.exists() {
            crate::wallet::write_private(&marker, &serde_json::to_vec(&identity)?)?;
            fs::File::open(root)?.sync_all()?;
        }
        let database = root.join("transactions");
        if database.exists() && !fs::symlink_metadata(&database)?.file_type().is_dir() {
            return Err(error("pool database must be a real directory"));
        }
        let mut options = Options::default();
        options.create_if_missing(true);
        options.set_write_buffer_size(2 * 1024 * 1024);
        options.set_max_write_buffer_number(2);
        options.set_max_open_files(32);
        Ok(Self {
            hybrid,
            db: DB::open(&options, database)?,
            poisoned: false,
        })
    }
    pub fn ensure_healthy(&self) -> Result<()> {
        if self.poisoned {
            return Err(error(
                "pool journal write outcome uncertain; restart required",
            ));
        }
        Ok(())
    }
    pub fn load(&self) -> Result<Vec<Stored>> {
        let mut stored = Vec::new();
        let mut bytes = 0usize;
        for item in self.db.iterator(IteratorMode::Start) {
            let (key, value) = item?;
            if key.len() == 33 && key[0] == b'w' {
                if !self.hybrid
                    || value.len() > qtsos_protocol::auth::MAX_ENVELOPE_BYTES
                    || self
                        .db
                        .get(super::journal::key(B256::from_slice(&key[1..])))?
                        .is_none()
                {
                    return Err(error("orphan or unsupported pool witness record"));
                }
                continue;
            }
            if key.len() != 33
                || key[0] != b't'
                || value.len() < 8
                || value.len() > MAX_TRANSACTION_BYTES + 8
            {
                return Err(error("corrupt or unsupported pool journal record"));
            }
            bytes = bytes
                .checked_add(value.len())
                .ok_or_else(|| error("pool recovery size overflow"))?;
            if stored.len() >= MAX_TRANSACTIONS || bytes > MAX_BYTES + 8 * MAX_TRANSACTIONS {
                return Err(error("pool journal recovery budget exceeded"));
            }
            let hash = B256::from_slice(&key[1..]);
            let hybrid = self
                .db
                .get(witness_key(hash))?
                .map(|w| {
                    if !self.hybrid || w.len() > qtsos_protocol::auth::MAX_ENVELOPE_BYTES {
                        return Err(error("invalid pool witness budget or profile"));
                    }
                    bytes = bytes
                        .checked_add(w.len())
                        .ok_or_else(|| error("pool recovery size overflow"))?;
                    Ok(HybridEnvelope::decode(&w)?)
                })
                .transpose()?;
            if bytes > MAX_BYTES + 8 * MAX_TRANSACTIONS
                || hybrid.as_ref().is_some_and(|e| e.payload != value[8..])
            {
                return Err(error("pool witness payload or recovery budget mismatch"));
            }
            if keccak256(&value[8..]) != hash {
                return Err(error("pool journal transaction hash mismatch"));
            }
            let mut timestamp = [0; 8];
            timestamp.copy_from_slice(&value[..8]);
            stored.push(Stored {
                hybrid,
                hash,
                timestamp_ms: u64::from_be_bytes(timestamp),
                raw: value[8..].to_vec(),
            });
        }
        Ok(stored)
    }
    pub fn update(
        &mut self,
        remove: &[B256],
        insert: Option<(B256, u64, &[u8], Option<&HybridEnvelope>)>,
    ) -> Result<()> {
        self.ensure_healthy()?;
        if remove.is_empty() && insert.is_none() {
            return Ok(());
        }
        let mut batch = WriteBatch::default();
        for hash in remove {
            batch.delete(key(*hash));
            batch.delete(witness_key(*hash));
        }
        if let Some((hash, timestamp, raw, hybrid)) = insert {
            if let Some(e) = hybrid {
                if !self.hybrid {
                    return Err(error("legacy pool cannot persist hybrid witnesses"));
                }
                batch.put(witness_key(hash), e.encode()?);
            } else {
                batch.delete(witness_key(hash));
            }
            let mut value = Vec::with_capacity(8 + raw.len());
            value.extend_from_slice(&timestamp.to_be_bytes());
            value.extend_from_slice(raw);
            batch.put(key(hash), value);
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        if let Err(error) = self.db.write_opt(batch, &options) {
            self.poisoned = true;
            return Err(error.into());
        }
        Ok(())
    }
}
