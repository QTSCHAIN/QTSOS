//! Authenticated local key history. It is not a substitute for consensus-anchored registry state.
use super::{
    Mldsa65Secret, Mldsa65Verifier, ML_DSA_65_PUBLIC_BYTES, ML_DSA_65_SIGNATURE_BYTES,
    ML_DSA_65_SUITE,
};
use crate::{invalid, keccak256, shieldbft::recover_address, Address, Result, B256};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_384};
use std::collections::BTreeMap;

pub const MAX_REGISTRY_BYTES: usize = 8 * 1024 * 1024;
const MAX_BINDINGS: usize = 256;
const BIND_CONTEXT: &[u8] = b"QTSOS-KEY-BIND-V1";
const ROTATE_CONTEXT: &[u8] = b"QTSOS-KEY-ROTATE-V1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainIdentity {
    pub genesis_hash: B256,
    pub chain_id: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GenesisKey {
    pub signer: Address,
    #[serde(with = "super::hex_bytes")]
    pub public_key: Vec<u8>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyBinding {
    pub version: u16,
    pub suite: u16,
    pub chain: ChainIdentity,
    pub signer: Address,
    pub epoch: u64,
    pub effective_height: u64,
    #[serde(with = "super::hex_bytes")]
    pub public_key: Vec<u8>,
    #[serde(with = "super::hex_bytes")]
    pub classical_signature: Vec<u8>,
    #[serde(with = "super::hex_bytes")]
    pub proof: Vec<u8>,
    #[serde(with = "super::hex_bytes")]
    pub previous_proof: Vec<u8>,
}
impl KeyBinding {
    pub fn request(
        chain: ChainIdentity,
        signer: Address,
        epoch: u64,
        effective_height: u64,
        public_key: Vec<u8>,
    ) -> Self {
        Self {
            version: 1,
            suite: ML_DSA_65_SUITE,
            chain,
            signer,
            epoch,
            effective_height,
            public_key,
            classical_signature: vec![],
            proof: vec![],
            previous_proof: vec![],
        }
    }
    fn statement(&self) -> Result<Vec<u8>> {
        if self.version != 1
            || self.suite != ML_DSA_65_SUITE
            || self.chain.chain_id == 0
            || self.epoch == 0
            || self.public_key.len() != ML_DSA_65_PUBLIC_BYTES
        {
            return Err(invalid("unsupported or malformed hybrid key binding"));
        }
        let mut out = b"QTSOS.KEY.BINDING\0".to_vec();
        out.extend(self.version.to_be_bytes());
        out.extend(self.suite.to_be_bytes());
        out.extend(self.chain.genesis_hash.as_slice());
        out.extend(self.chain.chain_id.to_be_bytes());
        out.extend(self.signer.as_slice());
        out.extend(self.epoch.to_be_bytes());
        out.extend(self.effective_height.to_be_bytes());
        out.extend(&self.public_key);
        Ok(out)
    }
    pub fn signing_hash(&self) -> Result<B256> {
        Ok(keccak256(self.statement()?))
    }
    fn proof_message(&self) -> Result<Vec<u8>> {
        let mut out = self.statement()?;
        out.extend(&self.classical_signature);
        Ok(out)
    }
    fn rotation_message(&self) -> Result<Vec<u8>> {
        let mut out = self.proof_message()?;
        out.extend(&self.proof);
        Ok(out)
    }
    pub fn authorize(
        mut self,
        classical_signature: Vec<u8>,
        key: &Mldsa65Secret,
        previous: Option<&Mldsa65Secret>,
    ) -> Result<Self> {
        if key.public_key() != self.public_key {
            return Err(invalid("binding key does not match the new signing key"));
        }
        self.classical_signature = classical_signature;
        self.verify_classical()?;
        self.proof = key.sign_raw(&self.proof_message()?, BIND_CONTEXT)?;
        if let Some(previous) = previous {
            self.previous_proof = previous.sign_raw(&self.rotation_message()?, ROTATE_CONTEXT)?;
        }
        self.validate_self()?;
        Ok(self)
    }
    fn verify_classical(&self) -> Result<()> {
        if self.classical_signature.len() != 65 || self.classical_signature[64] > 1 {
            return Err(invalid(
                "binding requires a canonical recoverable classical signature",
            ));
        }
        let sig = k256::ecdsa::Signature::from_slice(&self.classical_signature[..64])
            .map_err(|_| invalid("invalid binding signature"))?;
        if sig.normalize_s().is_some()
            || recover_address(self.signing_hash()?, &self.classical_signature)? != self.signer
        {
            return Err(invalid(
                "binding is not authorized by the classical address",
            ));
        }
        Ok(())
    }
    fn validate_self(&self) -> Result<()> {
        self.verify_classical()?;
        if !self.previous_proof.is_empty() && self.previous_proof.len() != ML_DSA_65_SIGNATURE_BYTES
        {
            return Err(invalid("invalid prior-key rotation proof length"));
        }
        Mldsa65Verifier::from_bytes(&self.public_key)?.verify_raw(
            &self.proof_message()?,
            &self.proof,
            BIND_CONTEXT,
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    registered_at: u64,
    binding: KeyBinding,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u16,
    chain: ChainIdentity,
    entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    genesis_keys: Vec<GenesisKey>,
}
#[derive(Clone)]
struct RegisteredKey {
    epoch: u64,
    effective: u64,
    public: Vec<u8>,
}
#[derive(Clone)]
pub struct KeyRegistry {
    chain: ChainIdentity,
    entries: Vec<Entry>,
    keys: BTreeMap<Address, Vec<RegisteredKey>>,
    genesis_keys: Vec<GenesisKey>,
}
impl KeyRegistry {
    pub fn new(chain: ChainIdentity) -> Result<Self> {
        if chain.chain_id == 0 || chain.genesis_hash == B256::ZERO {
            return Err(invalid(
                "registry requires a nonzero chain ID and genesis hash",
            ));
        }
        Ok(Self {
            chain,
            entries: vec![],
            keys: BTreeMap::new(),
            genesis_keys: Vec::new(),
        })
    }
    /// The caller must authenticate these keys against the immutable genesis profile.
    pub fn from_genesis(chain: ChainIdentity, keys: Vec<GenesisKey>) -> Result<Self> {
        let mut out = Self::new(chain)?;
        if keys.is_empty() || keys.len() > 16 || keys.windows(2).any(|p| p[0].signer >= p[1].signer)
        {
            return Err(invalid(
                "genesis PQ keys must contain 1..16 sorted unique signers",
            ));
        }
        for key in &keys {
            Mldsa65Verifier::from_bytes(&key.public_key)?;
            out.keys.insert(
                key.signer,
                vec![RegisteredKey {
                    epoch: 1,
                    effective: 0,
                    public: key.public_key.clone(),
                }],
            );
        }
        out.genesis_keys = keys;
        Ok(out)
    }
    pub fn genesis_keys(&self) -> &[GenesisKey] {
        &self.genesis_keys
    }
    pub fn identity(&self) -> &ChainIdentity {
        &self.chain
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn apply(&mut self, binding: KeyBinding, registered_at: u64) -> Result<()> {
        if self.entries.len() >= MAX_BINDINGS
            || binding.chain != self.chain
            || binding.effective_height < registered_at
            || self
                .entries
                .last()
                .is_some_and(|e| e.registered_at > registered_at)
        {
            return Err(invalid(
                "registry identity, capacity or monotonic height violation",
            ));
        }
        binding.validate_self()?;
        if let Some(previous) = self.keys.get(&binding.signer).and_then(|v| v.last()) {
            if previous.epoch.checked_add(1) != Some(binding.epoch)
                || binding.effective_height <= previous.effective
            {
                return Err(invalid("key rotations require consecutive epochs and strictly increasing effective heights"));
            }
            Mldsa65Verifier::from_bytes(&previous.public)?.verify_raw(
                &binding.rotation_message()?,
                &binding.previous_proof,
                ROTATE_CONTEXT,
            )?;
        } else if binding.epoch != 1 || !binding.previous_proof.is_empty() {
            return Err(invalid(
                "initial binding requires epoch one and no previous-key proof",
            ));
        }
        // All checks precede mutation. A rejected certificate cannot partially change history.
        self.keys
            .entry(binding.signer)
            .or_default()
            .push(RegisteredKey {
                epoch: binding.epoch,
                effective: binding.effective_height,
                public: binding.public_key.clone(),
            });
        self.entries.push(Entry {
            registered_at,
            binding,
        });
        Ok(())
    }
    pub fn key_at(&self, signer: Address, at: u64) -> Result<(u64, &[u8])> {
        self.keys
            .get(&signer)
            .and_then(|v| v.iter().rev().find(|k| k.effective <= at))
            .map(|k| (k.epoch, k.public.as_slice()))
            .ok_or_else(|| invalid("no bound post-quantum key at evaluation height"))
    }
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_REGISTRY_BYTES {
            return Err(invalid("registry snapshot byte budget exceeded"));
        }
        let snapshot: Snapshot =
            serde_json::from_slice(bytes).map_err(|_| invalid("invalid registry snapshot JSON"))?;
        if !matches!(snapshot.version, 1 | 2)
            || (snapshot.version == 1 && !snapshot.genesis_keys.is_empty())
            || (snapshot.version == 2 && snapshot.genesis_keys.is_empty())
            || snapshot.entries.len() > MAX_BINDINGS
        {
            return Err(invalid("unsupported registry version or entry budget"));
        }
        let mut registry = if snapshot.genesis_keys.is_empty() {
            Self::new(snapshot.chain)?
        } else {
            Self::from_genesis(snapshot.chain, snapshot.genesis_keys)?
        };
        for entry in snapshot.entries {
            registry.apply(entry.binding, entry.registered_at)?;
        }
        Ok(registry)
    }
    pub fn to_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec_pretty(&Snapshot {
            version: if self.genesis_keys.is_empty() { 1 } else { 2 },
            chain: self.chain.clone(),
            entries: self.entries.clone(),
            genesis_keys: self.genesis_keys.clone(),
        })
        .map_err(|e| invalid(e.to_string()))
    }
    /// Caller-pinned SHA3-384 digest, independent of JSON whitespace or key ordering.
    pub fn digest(&self) -> Result<[u8; 48]> {
        let mut hash = Sha3_384::new();
        hash.update(if self.genesis_keys.is_empty() {
            b"QTSOS.KEY.REGISTRY.V1\0"
        } else {
            b"QTSOS.KEY.REGISTRY.V2\0"
        });
        hash.update(self.chain.genesis_hash.as_slice());
        hash.update(self.chain.chain_id.to_be_bytes());
        if !self.genesis_keys.is_empty() {
            hash.update((self.genesis_keys.len() as u32).to_be_bytes());
            for key in &self.genesis_keys {
                hash.update(key.signer.as_slice());
                hash.update(&key.public_key);
            }
        }
        hash.update((self.entries.len() as u32).to_be_bytes());
        for e in &self.entries {
            hash.update(e.registered_at.to_be_bytes());
            hash.update(e.binding.proof_message()?);
            hash.update(&e.binding.proof);
            hash.update([u8::from(!e.binding.previous_proof.is_empty())]);
            hash.update(&e.binding.previous_proof);
        }
        Ok(hash.finalize().into())
    }
}
