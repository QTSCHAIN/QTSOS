//! ML-DSA-65 is provided by pinned fips204; QTSOS supplies domain separation and protocol policy.
use super::{AuthenticationContext, PostQuantumVerifier};
use crate::{invalid, Result};
use fips204::{
    ml_dsa_65 as ml,
    traits::{KeyGen, SerDes, Signer, Verifier},
};

pub const ML_DSA_65_SUITE: u16 = 1;
pub const ML_DSA_65_PUBLIC_BYTES: usize = ml::PK_LEN;
pub const ML_DSA_65_SIGNATURE_BYTES: usize = ml::SIG_LEN;
const CONTEXT: &[u8] = b"QTSOS-HYBRID-AUTH-V1";

/// Deliberately has no Debug, Clone, serialization or secret-export interface.
pub struct Mldsa65Secret(ml::PrivateKey);
impl Mldsa65Secret {
    /// Seed storage and CSPRNG generation belong to the encrypted wallet adapter.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(ml::KG::keygen_from_seed(seed).1)
    }
    pub fn public_key(&self) -> Vec<u8> {
        self.0.get_public_key().into_bytes().to_vec()
    }
    pub(crate) fn sign_raw(&self, message: &[u8], context: &[u8]) -> Result<Vec<u8>> {
        self.0
            .try_sign(message, context)
            .map(|s| s.to_vec())
            .map_err(invalid)
    }
    pub(crate) fn sign(
        &self,
        context: &AuthenticationContext,
        message: &[u8],
        classical: &[u8],
    ) -> Result<Vec<u8>> {
        self.sign_raw(&transcript(context, message, classical)?, CONTEXT)
    }
}

pub struct Mldsa65Verifier(ml::PublicKey);
impl Mldsa65Verifier {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let bytes: [u8; ml::PK_LEN] = bytes
            .try_into()
            .map_err(|_| invalid("ML-DSA-65 public key must be 1952 bytes"))?;
        ml::PublicKey::try_from_bytes(bytes)
            .map(Self)
            .map_err(invalid)
    }
    /// FIPS 204 pure external interface; also used to check independent ACVP vectors.
    pub fn verify_raw(&self, message: &[u8], signature: &[u8], context: &[u8]) -> Result<()> {
        if message.len() > super::MAX_ENVELOPE_BYTES || context.len() > 255 {
            return Err(invalid("ML-DSA input budget exceeded"));
        }
        let signature: &[u8; ml::SIG_LEN] = signature
            .try_into()
            .map_err(|_| invalid("ML-DSA-65 signature must be 3309 bytes"))?;
        if !self.0.verify(message, signature, context) {
            return Err(invalid("ML-DSA-65 signature verification failed"));
        }
        Ok(())
    }
}
impl PostQuantumVerifier for Mldsa65Verifier {
    fn suite_id(&self) -> u16 {
        ML_DSA_65_SUITE
    }
    /// Verifies the PQ half bound to a context, message and original classical proof bytes.
    /// Classical authorization and trusted key selection are enforced by HybridEnvelope::verify_at.
    fn verify(
        &self,
        context: &AuthenticationContext,
        message: &[u8],
        classical_signature: &[u8],
        pq_signature: &[u8],
    ) -> Result<()> {
        self.verify_raw(
            &transcript(context, message, classical_signature)?,
            pq_signature,
            CONTEXT,
        )
    }
}

fn transcript(c: &AuthenticationContext, message: &[u8], classical: &[u8]) -> Result<Vec<u8>> {
    if message.len() > super::MAX_PAYLOAD_BYTES + 8 || classical.len() > 65 {
        return Err(invalid("hybrid transcript budget exceeded"));
    }
    let mut out = b"QTSOS.HYBRID.TRANSCRIPT\0".to_vec();
    out.extend(1u16.to_be_bytes());
    out.extend(ML_DSA_65_SUITE.to_be_bytes());
    out.extend(c.genesis_hash.as_slice());
    out.extend(c.chain_id.to_be_bytes());
    out.extend(c.protocol_version.to_be_bytes());
    out.extend(c.height.to_be_bytes());
    out.extend(c.round.to_be_bytes());
    out.push(c.purpose);
    out.extend(c.signer.as_slice());
    out.extend(c.key_epoch.to_be_bytes());
    out.extend((message.len() as u32).to_be_bytes());
    out.extend(message);
    out.push(classical.len() as u8);
    out.extend(classical);
    Ok(out)
}
