//! Authentication is independent of consensus selection. Unimplemented PQ policies fail closed.
use crate::{Address, Error, Result, B256};

#[derive(Clone, Debug)]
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
        match self { Self::Legacy=>Ok(()),Self::HybridRequired{activation_height,..} if height<*activation_height=>Ok(()),_=>Err(Error::Unsupported("mandatory PQ profile is reserved but not implemented; classical-only fallback refused".into())) }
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
