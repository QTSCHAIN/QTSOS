//! Opt-in active QBFT. Consensus state, proof validation and signer persistence are separate.
pub(crate) mod codec;
pub(crate) mod engine;
pub(crate) mod journal;
#[cfg(test)]
#[path = "../../../../tests/common/mod.rs"]
mod support;
pub(crate) use engine::{Action, Engine};
use std::path::PathBuf;

pub struct ValidatorConfig {
    pub keystore: PathBuf,
    pub password_file: PathBuf,
    /// Local administrative RPC only; runtime rejects a non-loopback HTTP listener.
    pub vote_rpc: bool,
}
pub struct RemoteValidatorConfig {
    pub socket: PathBuf,
    pub credentials: PathBuf,
    pub vote_rpc: bool,
}
