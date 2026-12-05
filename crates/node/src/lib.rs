pub mod archive;
pub mod auth;
pub mod consensus;
pub mod diagnostics;
pub mod network;
pub mod pool;
pub mod replay;
pub mod resources;
pub mod rpc;
pub mod rpc_catalog;
mod rpc_types;
pub mod runtime;
mod server;
mod service;
#[cfg(unix)]
pub mod signer;
pub mod sync;
pub mod wallet;

/// Public implementation label, separate from the persisted protocol profile.
pub const CONSENSUS_IMPLEMENTATION: &str = "QTSOS ShieldBFT / London";

pub fn read_bounded(path: &std::path::Path, max: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let limit = (max as u64)
        .checked_add(1)
        .ok_or_else(|| error("file resource limit overflow"))?;
    std::fs::File::open(path)?
        .take(limit)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(error("file exceeds configured resource limit"));
    }
    Ok(bytes)
}

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub fn error(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(message.into()).into()
}

#[cfg(test)]
#[path = "../../../tests/common/mod.rs"]
mod test_support;
