//! Read-only access to Besu BONSAI v3 snapshots.
pub mod execution;
pub mod mpt;

use qtsos_protocol::{keccak256, safe_rlp as r, Address, Block, Header, B256, U256};
use rocksdb::{ColumnFamilyDescriptor, IteratorMode, Options, DB};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

pub const BLOCKCHAIN: u8 = 1;
pub const ACCOUNTS: u8 = 6;
pub const CODE: u8 = 7;
pub const STORAGE: u8 = 8;
pub const TRIE: u8 = 9;
pub const TRIE_LOG: u8 = 10;
pub const VARIABLES: u8 = 11;
const MAX_VALUE: usize = 256 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("RocksDB error: {0}")]
    Rocks(#[from] rocksdb::Error),
    #[error(transparent)]
    Protocol(#[from] qtsos_protocol::Error),
    #[error("unsupported storage: {0}")]
    Unsupported(String),
    #[error("corrupt data: {0}")]
    Corrupt(String),
    #[error("state unavailable: {0}")]
    Unavailable(String),
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Format {
    pub format: String,
    pub version: u32,
}
#[derive(Deserialize)]
struct Metadata {
    v2: Format,
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub enum FlatMode {
    Full,
    Partial,
}
#[derive(Clone, Debug, Serialize)]
pub struct Account {
    pub nonce: u64,
    pub balance: U256,
    pub storage_root: B256,
    pub code_hash: B256,
}
#[derive(Debug, Serialize)]
pub struct Inspection {
    pub format: Format,
    pub besu_software_version: Option<String>,
    pub database_path: PathBuf,
    pub column_families_hex: Vec<String>,
    pub flat_mode: FlatMode,
    pub code_key_mode: String,
    pub chain_head: Option<B256>,
    pub world_block_hash: B256,
    pub world_state_root: B256,
    pub world_header: qtsos_protocol::block::HeaderSummary,
    pub source_mode: &'static str,
}

pub struct BonsaiDb {
    db: DB,
    pub data_dir: PathBuf,
    pub database_dir: PathBuf,
    pub format: Format,
    software_version: Option<String>,
    pub flat_mode: FlatMode,
    pub world_block_hash: B256,
    pub world_root: B256,
    column_families: Vec<String>,
    _logs: tempfile::TempDir,
}

pub fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Corrupt("expected regular file".into()));
    }
    let mut out = Vec::new();
    file.by_ref().take((max + 1) as u64).read_to_end(&mut out)?;
    if out.len() > max {
        return Err(Error::Corrupt("file exceeds configured size limit".into()));
    }
    Ok(out)
}
fn hash_value(value: Vec<u8>, label: &str) -> Result<B256> {
    if value.len() != 32 {
        return Err(Error::Corrupt(format!("invalid {label} length")));
    }
    Ok(B256::from_slice(&value))
}
pub fn numbered_key(prefix: u8, n: u64) -> Vec<u8> {
    let mut k = vec![prefix];
    k.extend_from_slice(&U256::from(n).to_be_bytes::<32>());
    k
}
fn hashed_key(prefix: u8, h: B256) -> Vec<u8> {
    let mut k = vec![prefix];
    k.extend_from_slice(h.as_slice());
    k
}

impl BonsaiDb {
    /// The caller supplies an offline, consistent snapshot. This never opens a primary/writer.
    pub fn open(data_dir: &Path, database_override: Option<&Path>) -> Result<Self> {
        let data_dir = data_dir.canonicalize()?;
        let metadata: Metadata = serde_json::from_slice(&read_bounded(
            &data_dir.join("DATABASE_METADATA.json"),
            64 * 1024,
        )?)
        .map_err(|e| Error::Corrupt(format!("invalid DATABASE_METADATA.json: {e}")))?;
        if metadata.v2.format != "BONSAI" || metadata.v2.version != 3 {
            return Err(Error::Unsupported(format!(
                "expected BONSAI v3, found {} v{}",
                metadata.v2.format, metadata.v2.version
            )));
        }
        let version_file = data_dir.join("VERSION_METADATA.json");
        let software_version = if version_file.exists() {
            let value: serde_json::Value =
                serde_json::from_slice(&read_bounded(&version_file, 64 * 1024)?)
                    .map_err(|e| Error::Corrupt(format!("invalid VERSION_METADATA.json: {e}")))?;
            let version = value
                .get("besuVersion")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    Error::Corrupt("missing besuVersion in VERSION_METADATA.json".into())
                })?;
            if version != "26.2.0" && version != "UNKNOWN" {
                return Err(Error::Unsupported(format!(
                    "Besu software version {version} is outside the verified source profile"
                )));
            }
            Some(version.to_string())
        } else {
            None
        };
        let database_dir = database_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| data_dir.join("database"))
            .canonicalize()?;
        if !database_dir.join("CURRENT").is_file() {
            return Err(Error::Corrupt(
                "missing RocksDB CURRENT file; refusing to initialize a database".into(),
            ));
        }
        let logs = tempfile::tempdir()?;
        let mut opts = Options::default();
        opts.create_if_missing(false);
        opts.create_missing_column_families(false);
        opts.set_paranoid_checks(true);
        opts.set_max_open_files(256);
        opts.set_db_log_dir(logs.path());
        let names = DB::list_cf(&opts, &database_dir)?;
        for id in [
            BLOCKCHAIN, ACCOUNTS, CODE, STORAGE, TRIE, TRIE_LOG, VARIABLES,
        ] {
            let name = char::from(id).to_string();
            if !names.contains(&name) {
                return Err(Error::Corrupt(format!(
                    "missing required column family {id:02x}"
                )));
            }
        }
        let descriptors = names
            .iter()
            .map(|n| ColumnFamilyDescriptor::new(n.clone(), Options::default()))
            .collect::<Vec<_>>();
        let db = DB::open_cf_descriptors_read_only(&opts, &database_dir, descriptors, false)?;
        let column_families = names.iter().map(|n| hex::encode(n.as_bytes())).collect();
        let mut result = Self {
            db,
            data_dir,
            database_dir,
            format: metadata.v2,
            software_version,
            flat_mode: FlatMode::Partial,
            world_block_hash: B256::ZERO,
            world_root: B256::ZERO,
            column_families,
            _logs: logs,
        };
        result.flat_mode = match result.get(TRIE, b"flatDbStatus")?.as_deref() {
            Some([1]) => FlatMode::Full,
            Some([0]) | None => FlatMode::Partial,
            Some([]) => {
                return Err(Error::Unsupported(
                    "NO_FLATTENED mode is not implemented".into(),
                ))
            }
            _ => return Err(Error::Unsupported("unknown/archive flat DB mode".into())),
        };
        result.world_block_hash = hash_value(
            result.required(TRIE, b"worldBlockHash", "worldBlockHash")?,
            "worldBlockHash",
        )?;
        result.world_root = hash_value(
            result.required(TRIE, b"worldRoot", "worldRoot")?,
            "worldRoot",
        )?;
        let header = result.header_by_hash(result.world_block_hash)?;
        if header.state_root != result.world_root {
            return Err(Error::Corrupt(
                "worldRoot does not match worldBlockHash header state root".into(),
            ));
        }
        if result.canonical_hash(header.number)? != Some(result.world_block_hash) {
            return Err(Error::Unavailable(
                "world state does not belong to the canonical chain".into(),
            ));
        }
        Ok(result)
    }
    pub fn get(&self, cf: u8, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let name = char::from(cf).to_string();
        let cf = self
            .db
            .cf_handle(&name)
            .ok_or_else(|| Error::Corrupt(format!("column family {cf:02x} missing")))?;
        let value = self.db.get_pinned_cf(cf, key)?;
        value
            .map(|v| {
                if v.len() > MAX_VALUE {
                    Err(Error::Corrupt("value exceeds 256 MiB local bound".into()))
                } else {
                    Ok(v.to_vec())
                }
            })
            .transpose()
    }
    fn required(&self, cf: u8, key: &[u8], label: &str) -> Result<Vec<u8>> {
        self.get(cf, key)?.ok_or_else(|| {
            Error::Unavailable(format!("{label} missing (possibly pruned or incomplete)"))
        })
    }
    pub fn canonical_hash(&self, n: u64) -> Result<Option<B256>> {
        self.get(BLOCKCHAIN, &numbered_key(5, n))?
            .map(|v| hash_value(v, "canonical hash"))
            .transpose()
    }
    pub fn chain_head(&self) -> Result<Option<B256>> {
        self.get(VARIABLES, b"chainHeadHash")?
            .map(|v| hash_value(v, "chain head"))
            .transpose()
    }
    pub fn header_by_hash(&self, hash: B256) -> Result<Header> {
        let header =
            Header::decode(&self.required(BLOCKCHAIN, &hashed_key(2, hash), "block header")?)?;
        if header.hash()? != hash {
            return Err(Error::Corrupt("stored QBFT header hash mismatch".into()));
        }
        Ok(header)
    }
    pub fn header(&self, n: u64) -> Result<Header> {
        let h = self
            .canonical_hash(n)?
            .ok_or_else(|| Error::Unavailable(format!("canonical header {n} missing")))?;
        let header = self.header_by_hash(h)?;
        if header.number != n {
            return Err(Error::Corrupt("canonical number/header mismatch".into()));
        }
        Ok(header)
    }
    pub fn block(&self, n: u64) -> Result<Block> {
        let h = self.header(n)?;
        let hash = h.hash()?;
        let body = self.required(BLOCKCHAIN, &hashed_key(3, hash), "block body")?;
        Ok(Block::from_storage(&h.raw, &body)?)
    }
    pub fn receipts_raw(&self, n: u64) -> Result<Vec<u8>> {
        let h = self
            .canonical_hash(n)?
            .ok_or_else(|| Error::Unavailable("block number missing".into()))?;
        self.required(BLOCKCHAIN, &hashed_key(4, h), "on-disk receipt list")
    }
    pub fn world_header(&self) -> Result<Header> {
        self.header_by_hash(self.world_block_hash)
    }
    pub fn inspect(&self) -> Result<Inspection> {
        let name = char::from(CODE).to_string();
        let cf = self
            .db
            .cf_handle(&name)
            .ok_or_else(|| Error::Corrupt("code CF missing".into()))?;
        let mode = match self.db.iterator_cf(cf, IteratorMode::Start).next() {
            None => "empty",
            Some(Err(e)) => return Err(e.into()),
            Some(Ok((key, value))) => {
                if key.as_ref() == keccak256(&value).as_slice() {
                    "code_hash"
                } else {
                    "account_hash"
                }
            }
        };
        Ok(Inspection {
            format: self.format.clone(),
            besu_software_version: self.software_version.clone(),
            database_path: self.database_dir.clone(),
            column_families_hex: self.column_families.clone(),
            flat_mode: self.flat_mode,
            code_key_mode: mode.into(),
            chain_head: self.chain_head()?,
            world_block_hash: self.world_block_hash,
            world_state_root: self.world_root,
            world_header: self.world_header()?.summary()?,
            source_mode: "read_only_snapshot",
        })
    }
    pub fn account(&self, address: Address) -> Result<Option<Account>> {
        let key = keccak256(address);
        let value = match self.get(ACCOUNTS, key.as_slice())? {
            Some(v) => Some(v),
            None if self.flat_mode == FlatMode::Full => None,
            None => mpt::lookup(self, &[], self.world_root, key)?,
        };
        value.map(|v| decode_account(&v)).transpose()
    }
    pub fn code(&self, address: Address, expected: B256) -> Result<Vec<u8>> {
        if expected == keccak256([]) {
            return Ok(Vec::new());
        }
        for key in [keccak256(address), expected] {
            if let Some(code) = self.get(CODE, key.as_slice())? {
                if keccak256(&code) == expected {
                    return Ok(code);
                }
            }
        }
        Err(Error::Unavailable(
            "nonempty contract code missing or hash mismatch".into(),
        ))
    }
    pub fn storage(&self, address: Address, index: U256) -> Result<U256> {
        let Some(account) = self.account(address)? else {
            return Ok(U256::ZERO);
        };
        let account_hash = keccak256(address);
        let slot_hash = keccak256(index.to_be_bytes::<32>());
        let key = [account_hash.as_slice(), slot_hash.as_slice()].concat();
        if let Some(value) = self.get(STORAGE, &key)? {
            if value.len() > 32 {
                return Err(Error::Corrupt("flat storage exceeds 32 bytes".into()));
            }
            return Ok(U256::from_be_slice(&value));
        }
        if self.flat_mode == FlatMode::Full {
            return Ok(U256::ZERO);
        }
        match mpt::lookup(
            self,
            account_hash.as_slice(),
            account.storage_root,
            slot_hash,
        )? {
            Some(v) => Ok(r::decode(&v)?.uint()?),
            None => Ok(U256::ZERO),
        }
    }
}

pub fn decode_account(raw: &[u8]) -> Result<Account> {
    let root = r::decode(raw)?;
    let f = root.list()?;
    if f.len() != 4 {
        return Err(Error::Corrupt("account requires four RLP fields".into()));
    }
    let root = f[2].bytes()?;
    let code = f[3].bytes()?;
    let storage_root = if root.is_empty() {
        keccak256([0x80])
    } else {
        hash_value(root.to_vec(), "storage root")?
    };
    let code_hash = if code.is_empty() {
        keccak256([])
    } else {
        hash_value(code.to_vec(), "code hash")?
    };
    Ok(Account {
        nonce: f[0].u64()?,
        balance: f[1].uint()?,
        storage_root,
        code_hash,
    })
}
