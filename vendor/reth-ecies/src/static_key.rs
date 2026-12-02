//! QTSOS adapter: static RLPx ECDH can be performed by an isolated key process.
use alloy_primitives::B256;
use secp256k1::{PublicKey, SecretKey, SECP256K1};
use std::{fmt, io, sync::Arc};

pub trait StaticSecret: Send + Sync {
    fn public_key(&self) -> PublicKey;
    fn ecdh_x(&self, remote: &PublicKey) -> io::Result<B256>;
}
#[derive(Clone)]
pub struct StaticKey(Arc<dyn StaticSecret>);
impl StaticKey {
    pub fn external(key: impl StaticSecret + 'static) -> Self {
        Self(Arc::new(key))
    }
    pub fn public_key(&self) -> PublicKey {
        self.0.public_key()
    }
    pub fn ecdh_x(&self, remote: &PublicKey) -> io::Result<B256> {
        self.0.ecdh_x(remote)
    }
}
impl fmt::Debug for StaticKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("StaticKey")
            .field(&self.public_key())
            .finish()
    }
}
struct Local(SecretKey);
impl StaticSecret for Local {
    fn public_key(&self) -> PublicKey {
        self.0.public_key(SECP256K1)
    }
    fn ecdh_x(&self, remote: &PublicKey) -> io::Result<B256> {
        Ok(B256::from_slice(
            &secp256k1::ecdh::shared_secret_point(remote, &self.0)[..32],
        ))
    }
}
impl From<SecretKey> for StaticKey {
    fn from(key: SecretKey) -> Self {
        Self::external(Local(key))
    }
}
