//! Streaming, offline, execute-then-commit replay. The source supplies blocks, never trusted state.
use crate::{error, Result};
use qtsos_chain::Chain;
use qtsos_protocol::{block::HeaderSummary, safe_rlp as r, Block, ChainSpec, B256};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufReader, Read},
    path::Path,
    time::Instant,
};

#[derive(Clone, Copy)]
pub struct ReplayLimits {
    /// Local memory admission limit, not a consensus maximum.
    pub max_block_bytes: usize,
    pub max_source_bytes: u64,
}
impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            max_block_bytes: 256 * 1024 * 1024,
            max_source_bytes: 64 * 1024 * 1024 * 1024,
        }
    }
}

/// Concatenated canonical RLP lists, compatible with Besu `blocks export --format=RLP`.
/// Lengths are checked before allocation; EOF is legal only between complete lists.
pub struct BlockStream<R> {
    reader: R,
    limits: ReplayLimits,
    bytes: u64,
    hash: Sha256,
}
impl<R: Read> BlockStream<R> {
    pub fn new(reader: R, limits: ReplayLimits) -> Result<Self> {
        if limits.max_block_bytes == 0
            || limits.max_block_bytes > 1024 * 1024 * 1024
            || limits.max_source_bytes == 0
        {
            return Err(error(
                "invalid replay resource limits (block budget must be 1..=1 GiB)",
            ));
        }
        Ok(Self {
            reader,
            limits,
            bytes: 0,
            hash: Sha256::new(),
        })
    }
    fn exact(&mut self, bytes: &mut [u8]) -> Result<()> {
        let next = self
            .bytes
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| error("source length overflow"))?;
        if next > self.limits.max_source_bytes {
            return Err(error("replay source exceeds configured resource budget"));
        }
        self.reader.read_exact(bytes).map_err(|e| {
            error(format!(
                "truncated or unreadable RLP stream at byte {}: {e}",
                self.bytes
            ))
        })?;
        self.hash.update(&*bytes);
        self.bytes = next;
        Ok(())
    }
    pub fn next_block(&mut self) -> Result<Option<Block>> {
        let mut first = [0u8];
        loop {
            match self.reader.read(&mut first) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        self.bytes = self
            .bytes
            .checked_add(1)
            .ok_or_else(|| error("source length overflow"))?;
        if self.bytes > self.limits.max_source_bytes {
            return Err(error("replay source exceeds configured resource budget"));
        }
        self.hash.update(first);
        if first[0] < 0xc0 {
            return Err(error(
                "RLP history must contain block lists, not byte strings",
            ));
        }
        let mut prefix = vec![first[0]];
        let payload = if first[0] <= 0xf7 {
            usize::from(first[0] - 0xc0)
        } else {
            let count = usize::from(first[0] - 0xf7);
            let mut length = vec![0; count];
            self.exact(&mut length)?;
            if length[0] == 0 {
                return Err(error("noncanonical RLP stream length"));
            }
            let mut size = 0usize;
            for byte in &length {
                size = size
                    .checked_mul(256)
                    .and_then(|v| v.checked_add(usize::from(*byte)))
                    .ok_or_else(|| error("RLP stream length overflow"))?;
            }
            if size < 56 {
                return Err(error("noncanonical RLP stream length"));
            }
            prefix.extend(length);
            size
        };
        let total = prefix
            .len()
            .checked_add(payload)
            .ok_or_else(|| error("RLP stream length overflow"))?;
        if total > self.limits.max_block_bytes {
            return Err(error(format!(
                "block requires {total} bytes, exceeding local replay resource budget {}",
                self.limits.max_block_bytes
            )));
        }
        if self
            .bytes
            .checked_add(payload as u64)
            .is_none_or(|n| n > self.limits.max_source_bytes)
        {
            return Err(error("replay source exceeds configured resource budget"));
        }
        let offset = prefix.len();
        prefix
            .try_reserve_exact(payload)
            .map_err(|_| error("unable to reserve replay block memory"))?;
        prefix.resize(total, 0);
        self.exact(&mut prefix[offset..])?;
        Ok(Some(Block::decode(&prefix)?))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayReport {
    pub chain_id: u64,
    pub genesis_hash: B256,
    pub rules: serde_json::Value,
    pub reexecuted_history: bool,
    pub network_access: bool,
    pub source_bytes: u64,
    pub source_sha256: String,
    pub blocks_including_genesis: u64,
    pub transactions: u64,
    pub maximum_block_bytes: usize,
    pub maximum_transaction_bytes: usize,
    pub duration_ms: u128,
    pub head: HeaderSummary,
}

/// A fresh database is built in a sibling temporary directory, then its single RocksDB
/// directory is moved into an exclusively created output. No existing database is opened.
pub fn replay(
    spec: ChainSpec,
    source: &Path,
    output: &Path,
    expected_number: u64,
    expected_hash: B256,
    limits: ReplayLimits,
) -> Result<ReplayReport> {
    if fs::symlink_metadata(output).is_ok() {
        return Err(error("replay output must not exist"));
    }
    let input = File::open(source)?;
    let before = input.metadata()?;
    if !before.is_file() {
        return Err(error("replay source must be a regular file"));
    }
    if before.len() > limits.max_source_bytes {
        return Err(error("replay source exceeds configured resource budget"));
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    let stage = tempfile::Builder::new()
        .prefix(".qtsos-replay-")
        .tempdir_in(&parent)?;
    let database = stage.path().join("data");
    let mut stream = BlockStream::new(BufReader::new(input), limits)?;
    let genesis = stream
        .next_block()?
        .ok_or_else(|| error("history is empty; genesis block is required"))?;
    let canonical_genesis = r::list(&[spec.genesis.raw.clone(), r::list(&[]), r::list(&[])]);
    if genesis.raw != canonical_genesis {
        return Err(error(
            "history must start with the exact configured genesis block",
        ));
    }
    let start = Instant::now();
    let chain_id = spec.chain_id;
    let genesis_hash = spec.genesis.hash()?;
    let rules = serde_json::json!({"profile":"london-qbft-header-v1","genesisGasLimit":spec.genesis.gas_limit,
        "contractSizeLimit":spec.contract_size_limit,"epochLength":spec.epoch_length,
        "blockPeriodSeconds":spec.block_period,"requestTimeoutSeconds":spec.request_timeout,
        "miningBeneficiary":spec.mining_beneficiary,"genesisBaseFee":spec.genesis.base_fee});
    let mut chain = Chain::open(&database, spec)?;
    let mut transactions = 0u64;
    let mut maximum_block_bytes = genesis.raw.len();
    let mut maximum_transaction_bytes = 0;
    while let Some(block) = stream.next_block()? {
        if chain.head().number >= expected_number {
            return Err(error("history contains blocks beyond the expected target"));
        }
        maximum_block_bytes = maximum_block_bytes.max(block.raw.len());
        for tx in &block.transactions {
            maximum_transaction_bytes = maximum_transaction_bytes.max(tx.len());
        }
        let report = chain.import(&block).map_err(|e| {
            error(format!(
                "offline replay rejected block #{}: {e}",
                block.header.number
            ))
        })?;
        transactions = transactions
            .checked_add(report.transactions as u64)
            .ok_or_else(|| error("transaction count overflow"))?;
    }
    if chain.head().number != expected_number || chain.head().hash()? != expected_hash {
        return Err(error(format!("incomplete or different history: expected #{expected_number} {expected_hash}, got #{} {}", chain.head().number, chain.head().hash()?)));
    }
    let after = stream.reader.get_ref().metadata()?;
    if before.len() != after.len()
        || before.modified()? != after.modified()?
        || stream.bytes != before.len()
    {
        return Err(error("history source changed during replay"));
    }
    let report = ReplayReport {
        chain_id,
        genesis_hash,
        rules,
        reexecuted_history: true,
        network_access: false,
        source_bytes: stream.bytes,
        source_sha256: hex::encode(stream.hash.finalize()),
        blocks_including_genesis: expected_number
            .checked_add(1)
            .ok_or_else(|| error("block count overflow"))?,
        transactions,
        maximum_block_bytes,
        maximum_transaction_bytes,
        duration_ms: start.elapsed().as_millis(),
        head: chain.head().summary()?,
    };
    drop(chain);
    // create_dir refuses any preexisting path, including symlinks and empty directories.
    fs::create_dir(output)?;
    if let Err(e) = fs::rename(database.join("chain.db"), output.join("chain.db")) {
        let _ = fs::remove_dir(output);
        return Err(e.into());
    }
    File::open(output)?.sync_all()?;
    File::open(parent)?.sync_all()?;
    Ok(report)
}
