//! `RLPx` ECIES framed transport protocol.

#![doc(
    html_logo_url = "https://raw.githubusercontent.com/paradigmxyz/reth/main/assets/reth-docs.png",
    html_favicon_url = "https://avatars0.githubusercontent.com/u/97369466?s=256",
    issue_tracker_base_url = "https://github.com/paradigmxyz/reth/issues/"
)]
#![allow(deprecated)]

pub mod algorithm;
pub mod mac;
mod static_key;
pub mod stream;
pub mod util;
pub use static_key::{StaticKey, StaticSecret};

mod error;
pub use error::{ECIESError, ECIESErrorImpl};

pub mod codec;

use alloy_primitives::{
    bytes::{Bytes, BytesMut},
    B512 as PeerId,
};

/// Raw egress values for an ECIES protocol
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EgressECIESValue {
    /// The AUTH message being sent out
    Auth,
    /// The ACK message being sent out
    Ack,
    /// The message being sent out (wrapped bytes)
    Message(Bytes),
}

/// Raw ingress values for an ECIES protocol
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngressECIESValue {
    /// Receiving a message from a [`PeerId`]
    AuthReceive(PeerId),
    /// Receiving an ACK message
    Ack,
    /// Receiving a message
    Message(BytesMut),
}

/// QTSOS adapter for Reth peer public-key conversion.
pub fn pk2id(key: &secp256k1::PublicKey) -> alloy_primitives::B512 {
    alloy_primitives::B512::from_slice(&key.serialize_uncompressed()[1..])
}
pub fn id2pk(id: alloy_primitives::B512) -> Result<secp256k1::PublicKey, secp256k1::Error> {
    let mut bytes = [0u8; 65];
    bytes[0] = 4;
    bytes[1..].copy_from_slice(id.as_slice());
    secp256k1::PublicKey::from_slice(&bytes)
}
