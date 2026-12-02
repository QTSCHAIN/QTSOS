//! An independent certificate-verified block archive; never writes the Besu source database.
use crate::{error, Result};
use qtsos_protocol::{Block, ConsensusVerifier, Header, QbftVerifier, B256};
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub struct Archive {
    root: PathBuf,
    lock: PathBuf,
    pub base_number: u64,
    pub base_hash: B256,
}
impl Drop for Archive {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock);
    }
}
#[derive(Serialize)]
struct Manifest {
    schema: u32,
    chain_id: u64,
    genesis_hash: B256,
    base_number: u64,
    base_hash: B256,
    tip_number: u64,
    tip_hash: B256,
    validation: &'static str,
    execution_verified: bool,
}

fn resolved_target(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut parent = absolute.as_path();
    let mut tail = Vec::new();
    while !parent.exists() {
        let name = parent
            .file_name()
            .ok_or_else(|| error("invalid archive path"))?;
        if name == ".." || name == "." {
            return Err(error("non-normalized archive path"));
        }
        tail.push(name.to_os_string());
        parent = parent
            .parent()
            .ok_or_else(|| error("archive ancestor missing"))?;
    }
    let mut result = parent.canonicalize()?;
    for component in tail.iter().rev() {
        result.push(component);
    }
    Ok(result)
}
impl Archive {
    pub fn open(
        root: &Path,
        protected: &[PathBuf],
        base: &Header,
        genesis_hash: B256,
        chain_id: u64,
    ) -> Result<Self> {
        let resolved = resolved_target(root)?;
        for ancestor in resolved.ancestors() {
            if ancestor.join("DATABASE_METADATA.json").exists()
                || ancestor.join("CURRENT").exists()
                || ancestor.join("chain.db").exists()
            {
                return Err(error(
                    "archive path is inside an existing QTSOS/Besu/RocksDB database; refusing to write",
                ));
            }
        }
        for path in protected {
            let path = path.canonicalize()?;
            if resolved.starts_with(&path) || path.starts_with(&resolved) {
                return Err(error(
                    "archive must be separate from the Besu data/database directory",
                ));
            }
        }
        fs::create_dir_all(&resolved)?;
        let lock = resolved.join("sync.lock");
        let mut lockfile=OpenOptions::new().write(true).create_new(true).open(&lock).map_err(|_|error("archive is locked; do not run two sync processes (remove stale sync.lock only after confirming its process stopped)"))?;
        writeln!(lockfile, "{}", std::process::id())?;
        let archive = Self {
            root: resolved,
            lock,
            base_number: base.number,
            base_hash: base.hash()?,
        };
        fs::create_dir_all(archive.root.join("blocks"))?;
        let manifest_path = archive.root.join("manifest.json");
        if manifest_path.exists() {
            let value: serde_json::Value =
                serde_json::from_slice(&crate::read_bounded(&manifest_path, 64 * 1024)?)?;
            if value.get("schema").and_then(|v| v.as_u64()) != Some(1)
                || value.get("chain_id").and_then(|v| v.as_u64()) != Some(chain_id)
                || value.get("genesis_hash") != Some(&serde_json::to_value(genesis_hash)?)
                || value.get("base_hash") != Some(&serde_json::to_value(archive.base_hash)?)
                || value.get("base_number").and_then(|v| v.as_u64()) != Some(base.number)
            {
                return Err(error("archive identity/base checkpoint mismatch"));
            }
        }
        Ok(archive)
    }
    fn block_path(&self, n: u64) -> PathBuf {
        self.root.join("blocks").join(format!("{n:020}.rlp"))
    }
    /// Revalidate archive bytes rather than trusting an editable manifest/snapshot.
    pub fn replay(&self, verifier: &mut QbftVerifier, mut parent: Header) -> Result<Header> {
        loop {
            let next = parent
                .number
                .checked_add(1)
                .ok_or_else(|| error("height overflow"))?;
            let path = self.block_path(next);
            if !path.exists() {
                break;
            }
            let raw = crate::read_bounded(&path, 256 * 1024 * 1024)?;
            let block = Block::decode(&raw)?;
            verifier.verify_next(&parent, &block)?;
            parent = block.header;
        }
        for entry in fs::read_dir(self.root.join("blocks"))? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if let Some(n) = name
                .strip_suffix(".rlp")
                .and_then(|n| n.parse::<u64>().ok())
            {
                if n > parent.number || n <= self.base_number {
                    return Err(error("archive contains a gap or out-of-range block file"));
                }
            }
        }
        Ok(parent)
    }
    pub fn append(&self, block: &Block) -> Result<()> {
        let target = self.block_path(block.header.number);
        if target.exists() {
            return Err(error("refusing to overwrite an archived finalized block"));
        }
        let mut file = tempfile::NamedTempFile::new_in(self.root.join("blocks"))?;
        file.write_all(&block.raw)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(target)
            .map_err(|e| error(format!("archive append failed: {}", e.error)))?;
        File::open(self.root.join("blocks"))?.sync_all()?;
        Ok(())
    }
    pub fn checkpoint(&self, verifier: &QbftVerifier, header: &Header) -> Result<()> {
        let manifest = Manifest {
            schema: 1,
            chain_id: verifier.spec.chain_id,
            genesis_hash: verifier.spec.genesis.hash()?,
            base_number: self.base_number,
            base_hash: self.base_hash,
            tip_number: header.number,
            tip_hash: header.hash()?,
            validation: "qbft_header_certificate_and_transaction_root",
            execution_verified: false,
        };
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer_pretty(&mut file, &manifest)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(self.root.join("manifest.json"))
            .map_err(|e| error(format!("checkpoint failed: {}", e.error)))?;
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
}
