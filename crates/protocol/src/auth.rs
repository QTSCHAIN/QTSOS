//! Authentication is independent of consensus selection. Legacy blocks never enable unbound PQ policies.
use crate::{Address, Error, Result, B256};
use serde::{Deserialize, Serialize};
mod chain;
mod consensus;
mod hybrid;
pub use consensus::{sign_consensus, verify_commit_certificate, ConsensusSeal};
mod mldsa;
mod registry;
pub use chain::{
    registration_binding, registration_input, transaction_key, transition_registry,
    verify_registry_block, verify_transaction_witness, BlockAuthentication, CompactWitness,
    HybridConfig, MAX_BLOCK_AUTH_BYTES, MAX_BLOCK_WITNESSES, MAX_CONSENSUS_TRANSACTION_BYTES,
    MAX_HYBRID_TRANSACTIONS, MAX_REGISTRATIONS_PER_BLOCK, REGISTRY_ADDRESS,
};
pub use hybrid::{
    HybridEnvelope, HybridPolicy, Purpose, VerifiedAuthorization, MAX_ENVELOPE_BYTES,
    MAX_PAYLOAD_BYTES,
};
pub use mldsa::{
    Mldsa65Secret, Mldsa65Verifier, ML_DSA_65_PUBLIC_BYTES, ML_DSA_65_SIGNATURE_BYTES,
    ML_DSA_65_SUITE,
};
pub use registry::{ChainIdentity, GenesisKey, KeyBinding, KeyRegistry, MAX_REGISTRY_BYTES};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthenticationContext {
    pub genesis_hash: B256,
    pub chain_id: u64,
    pub protocol_version: u32,
    pub height: u64,
    pub round: u64,
    pub purpose: u8,
    pub signer: Address,
    pub key_epoch: u64,
}
pub trait PostQuantumVerifier: Send + Sync {
    fn suite_id(&self) -> u16;
    fn verify(
        &self,
        context: &AuthenticationContext,
        message: &[u8],
        classical_signature: &[u8],
        pq_signature: &[u8],
    ) -> Result<()>;
}
#[derive(Clone, Debug, Default)]
pub enum AuthenticationPolicy {
    #[default]
    Legacy,
    HybridRequired {
        activation_height: u64,
        suite_id: u16,
    },
}
impl AuthenticationPolicy {
    pub fn ensure_supported(&self, height: u64) -> Result<()> {
        match self { Self::Legacy=>Ok(()),Self::HybridRequired{activation_height,..} if height<*activation_height=>Ok(()),_=>Err(Error::Unsupported("this standalone authentication policy cannot activate a chain; use an explicitly committed hybrid consensus profile".into())) }
    }
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("0x{}", hex::encode(bytes)))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        crate::decode_hex(&text, super::MAX_ENVELOPE_BYTES).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mandatory_pq_never_falls_back() {
        let p = AuthenticationPolicy::HybridRequired {
            activation_height: 10,
            suite_id: 1,
        };
        assert!(p.ensure_supported(9).is_ok());
        assert!(p.ensure_supported(10).is_err());
    }
}
