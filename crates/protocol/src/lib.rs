//! QTSOS chain encoding, signed London transactions, ShieldBFT certificates and authentication.
#![cfg_attr(test, allow(clippy::unwrap_used))]
pub mod auth;
pub mod block;
pub mod shieldbft;

/// Compatibility path for existing Rust integrations.
#[doc(hidden)]
pub use shieldbft as qbft;
pub mod safe_rlp;
pub mod spec;
pub mod transaction;

pub use alloy_primitives::{keccak256, Address, B256, U256};
pub use block::{Block, Header};
pub use shieldbft::{ConsensusVerifier, QbftVerifier, ValidatorSnapshot};
pub use spec::ChainSpec;

/// Human-readable engine name. Wire identifiers and persisted profiles remain stable.
pub const CONSENSUS_NAME: &str = "ShieldBFT";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid data: {0}")]
    Invalid(String),
    #[error("unsupported protocol: {0}")]
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;
pub fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

pub fn decode_hex(input: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let value = input
        .strip_prefix("0x")
        .ok_or_else(|| invalid("hex value must have 0x prefix"))?;
    if value.len() / 2 > max_bytes || value.len() % 2 != 0 {
        return Err(invalid("hex length exceeds limit or is odd"));
    }
    hex::decode(value).map_err(|_| invalid("invalid hexadecimal data"))
}
