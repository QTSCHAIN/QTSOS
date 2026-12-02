//! Network blocks enter the same execute-then-commit interface as offline imports.
use crate::{error, rpc::BlockSource, Result};
use qtsos_chain::{Chain, ImportReport};
use qtsos_protocol::{Block, ChainSpec};
use serde::Serialize;
use std::path::Path;

/// Authenticate network identity before creating any local database.
pub fn connect(source: &mut impl BlockSource, directory: &Path, spec: ChainSpec) -> Result<Chain> {
    if source.chain_id()? != spec.chain_id {
        return Err(error("RPC chain ID mismatch"));
    }
    let genesis = Block::decode(&source.raw_block(0)?)?;
    genesis.verify_body()?;
    if genesis.header.hash()? != spec.genesis.hash()? {
        return Err(error("RPC genesis hash mismatch"));
    }
    Ok(Chain::open(directory, spec)?)
}

#[derive(Debug, Serialize)]
pub struct SyncReport {
    pub transport: &'static str,
    pub downloaded: u64,
    pub remote_height: u64,
    pub head_number: u64,
    pub execution_verified: bool,
}

pub fn advance(
    source: &mut impl BlockSource,
    chain: &mut Chain,
    to: Option<u64>,
    max_blocks: u64,
    mut on_import: impl FnMut(ImportReport) -> Result<()>,
) -> Result<SyncReport> {
    if max_blocks == 0 {
        return Err(error("max blocks must be nonzero"));
    }
    let remote_height = source.latest()?;
    if remote_height < chain.head().number {
        return Err(error(
            "RPC is behind the local finalized head; refusing rollback",
        ));
    }
    let remote_head = Block::decode(&source.raw_block(chain.head().number)?)?;
    remote_head.verify_body()?;
    if remote_head.header.hash()? != chain.head().hash()? {
        return Err(error(
            "RPC conflicts with the local finalized head; refusing rollback",
        ));
    }
    let target = to.unwrap_or(remote_height).min(remote_height);
    let mut downloaded = 0;
    while chain.head().number < target && downloaded < max_blocks {
        let number = chain
            .head()
            .number
            .checked_add(1)
            .ok_or_else(|| error("block height overflow"))?;
        let block = Block::decode(&source.raw_block(number)?)?;
        let report = chain.import(&block)?;
        downloaded += 1;
        on_import(report)?;
    }
    Ok(SyncReport {
        transport: "rpc_execute_and_commit",
        downloaded,
        remote_height,
        head_number: chain.head().number,
        execution_verified: true,
    })
}
