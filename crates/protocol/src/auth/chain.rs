//! Experimental transaction-authentication profile. The exact profile is committed in genesis.
use super::{
    AuthenticationContext, GenesisKey, HybridEnvelope, KeyBinding, MAX_PAYLOAD_BYTES,
    ML_DSA_65_SIGNATURE_BYTES, ML_DSA_65_SUITE,
};
use crate::{invalid, safe_rlp as r, transaction::SignedTransaction, Address, Result};
use serde::{Deserialize, Serialize};
pub const REGISTRY_ADDRESS: Address = Address::new([
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x7a, 1,
]);
pub const MAX_BLOCK_AUTH_BYTES: usize = 64 * 1024;
pub const MAX_BLOCK_WITNESSES: usize = 16;
pub const MAX_REGISTRATIONS_PER_BLOCK: usize = 8;
pub const MAX_HYBRID_TRANSACTIONS: usize = 64;
pub const MAX_CONSENSUS_TRANSACTION_BYTES: usize = 384 * 1024;
const GENESIS_MAGIC: &[u8] = b"QTSHG001";
const BLOCK_MAGIC: &[u8] = b"QTSHB001";
const REG_MAGIC: &[u8] = b"QTSKEY01";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HybridConfig {
    pub version: u16,
    pub suite: u16,
    pub activation_height: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_activation_height: Option<u64>,
    pub genesis_keys: Vec<GenesisKey>,
}
impl HybridConfig {
    pub fn validate(&self) -> Result<()> {
        if !matches!(
            (self.version, self.consensus_activation_height),
            (1, None) | (2, Some(1..))
        ) || self.suite != ML_DSA_65_SUITE
            || self.activation_height == 0
            || self.genesis_keys.is_empty()
            || self.genesis_keys.len() > 16
            || self
                .genesis_keys
                .windows(2)
                .any(|p| p[0].signer >= p[1].signer)
        {
            return Err(invalid("invalid experimental hybrid genesis profile"));
        }
        for k in &self.genesis_keys {
            super::Mldsa65Verifier::from_bytes(&k.public_key)?;
        }
        Ok(())
    }
    pub fn genesis_extension(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut fields = vec![
            r::bytes(GENESIS_MAGIC),
            r::number(u64::from(self.version)),
            r::number(u64::from(self.suite)),
            r::number(self.activation_height),
            r::list(
                &self
                    .genesis_keys
                    .iter()
                    .map(|k| r::list(&[r::bytes(k.signer.as_slice()), r::bytes(&k.public_key)]))
                    .collect::<Vec<_>>(),
            ),
        ];
        if let Some(height) = self.consensus_activation_height {
            fields.push(r::number(height));
        }
        Ok(r::list(&fields))
    }
}
#[derive(Clone, Debug)]
pub struct CompactWitness {
    pub index: u64,
    pub from: u64,
    pub until: u64,
    pub epoch: u64,
    pub signature: Vec<u8>,
}
impl CompactWitness {
    pub fn from_envelope(index: u64, e: &HybridEnvelope) -> Result<Self> {
        e.encode()?;
        if e.context.purpose != super::Purpose::Transaction.id() {
            return Err(invalid("block witness must authorize a transaction"));
        }
        Ok(Self {
            index,
            from: e.context.height,
            until: e.valid_until,
            epoch: e.context.key_epoch,
            signature: e.pq_signature.clone(),
        })
    }
    pub fn envelope(&self, raw: Vec<u8>, chain: super::ChainIdentity) -> Result<HybridEnvelope> {
        let tx = SignedTransaction::decode(&raw, chain.chain_id)?;
        Ok(HybridEnvelope {
            version: 1,
            suite: 1,
            context: AuthenticationContext {
                genesis_hash: chain.genesis_hash,
                chain_id: chain.chain_id,
                protocol_version: 1,
                height: self.from,
                round: 0,
                purpose: super::Purpose::Transaction.id(),
                signer: tx.signer,
                key_epoch: self.epoch,
            },
            valid_until: self.until,
            payload: raw,
            classical_signature: vec![],
            pq_signature: self.signature.clone(),
        })
    }
}
#[derive(Clone, Debug)]
pub struct BlockAuthentication {
    pub parent_root: [u8; 48],
    pub registry_root: [u8; 48],
    pub witnesses: Vec<CompactWitness>,
}
impl BlockAuthentication {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.witnesses.len() > MAX_BLOCK_WITNESSES
            || self.witnesses.windows(2).any(|p| p[0].index >= p[1].index)
            || self
                .witnesses
                .iter()
                .any(|w| w.signature.len() != ML_DSA_65_SIGNATURE_BYTES)
        {
            return Err(invalid("invalid ordered block authentication witness set"));
        }
        let bytes = r::list(&[
            r::bytes(BLOCK_MAGIC),
            r::bytes(&self.parent_root),
            r::bytes(&self.registry_root),
            r::list(
                &self
                    .witnesses
                    .iter()
                    .map(|w| {
                        r::list(&[
                            r::number(w.index),
                            r::number(w.from),
                            r::number(w.until),
                            r::number(w.epoch),
                            r::bytes(&w.signature),
                        ])
                    })
                    .collect::<Vec<_>>(),
            ),
        ]);
        if bytes.len() > MAX_BLOCK_AUTH_BYTES {
            return Err(invalid("block authentication byte budget exceeded"));
        }
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BLOCK_AUTH_BYTES {
            return Err(invalid("block authentication byte budget exceeded"));
        }
        let root = r::decode(bytes)?;
        let f = root.list()?;
        if f.len() != 4 || f[0].bytes()? != BLOCK_MAGIC {
            return Err(invalid("unsupported block authentication extension"));
        }
        let parent_root = f[1]
            .bytes()?
            .try_into()
            .map_err(|_| invalid("invalid parent registry root"))?;
        let registry_root = f[2]
            .bytes()?
            .try_into()
            .map_err(|_| invalid("invalid registry root"))?;
        let records = f[3].list()?;
        if records.len() > MAX_BLOCK_WITNESSES {
            return Err(invalid("block witness count limit exceeded"));
        }
        let mut witnesses = vec![];
        for v in records {
            let p = v.list()?;
            if p.len() != 5 {
                return Err(invalid("invalid block witness record"));
            }
            witnesses.push(CompactWitness {
                index: p[0].u64()?,
                from: p[1].u64()?,
                until: p[2].u64()?,
                epoch: p[3].u64()?,
                signature: p[4].bytes()?.to_vec(),
            });
        }
        let out = Self {
            parent_root,
            registry_root,
            witnesses,
        };
        if out.encode()? != bytes {
            return Err(invalid("noncanonical block authentication encoding"));
        }
        Ok(out)
    }
}
pub fn registration_input(binding: &KeyBinding) -> Result<Vec<u8>> {
    let mut out = REG_MAGIC.to_vec();
    out.extend(serde_json::to_vec(binding).map_err(|_| invalid("binding serialization failed"))?);
    if out.len() > 32 * 1024 {
        return Err(invalid("registration calldata budget exceeded"));
    }
    Ok(out)
}
pub fn registration_binding(tx: &SignedTransaction) -> Result<Option<KeyBinding>> {
    if tx.to != Some(REGISTRY_ADDRESS) {
        return Ok(None);
    }
    if tx.value != crate::U256::ZERO
        || !tx.input.starts_with(REG_MAGIC)
        || tx.input.len() > 32 * 1024
        || tx.chain_id.is_none()
    {
        return Err(invalid("registry transactions require chain protection, zero value and canonical binding calldata"));
    }
    let binding: KeyBinding = serde_json::from_slice(&tx.input[REG_MAGIC.len()..])
        .map_err(|_| invalid("invalid registration certificate"))?;
    if binding.signer != tx.signer || registration_input(&binding)? != tx.input {
        return Err(invalid("registration owner or canonical calldata mismatch"));
    }
    Ok(Some(binding))
}

/// For first enrollment, the owner-authorized certificate selects the new key only for this
/// exact registry transaction. Known accounts use their currently active key, including rotations.
pub fn transaction_key(
    registry: &super::KeyRegistry,
    raw: &[u8],
    at: u64,
) -> Result<(u64, Vec<u8>)> {
    let tx = SignedTransaction::decode(raw, registry.identity().chain_id)?;
    if !registry.genesis_keys().is_empty() {
        if let Some(binding) = registration_binding(&tx)? {
            if binding.effective_height <= at {
                return Err(invalid(
                    "registration key must become effective after its containing block",
                ));
            }
            let mut prospective = registry.clone();
            prospective.apply(binding.clone(), at)?;
            if registry.key_at(tx.signer, u64::MAX).is_err() {
                if binding.epoch != 1 {
                    return Err(invalid("initial registration requires epoch one"));
                }
                return Ok((1, binding.public_key));
            }
        }
    }
    registry.key_at(tx.signer, at).map(|(e, p)| (e, p.to_vec()))
}
pub fn verify_transaction_witness(
    registry: &super::KeyRegistry,
    envelope: &HybridEnvelope,
    at: u64,
) -> Result<super::VerifiedAuthorization> {
    let (epoch, public) = transaction_key(registry, &envelope.payload, at)?;
    envelope.verify_selected_key(
        registry.identity(),
        at,
        super::Purpose::Transaction,
        0,
        epoch,
        &public,
    )
}

pub fn transition_registry(
    spec: &crate::ChainSpec,
    parent: &super::KeyRegistry,
    number: u64,
    transactions: &[Vec<u8>],
    witnesses: &[CompactWitness],
) -> crate::Result<super::KeyRegistry> {
    let profile = spec
        .hybrid
        .as_ref()
        .ok_or_else(|| invalid("hybrid profile is not configured"))?;
    if (profile.consensus_activation_height.is_some()
        && transactions
            .iter()
            .try_fold(0usize, |n, tx| n.checked_add(tx.len()))
            .is_none_or(|n| n > MAX_CONSENSUS_TRANSACTION_BYTES))
        || transactions.len() > MAX_HYBRID_TRANSACTIONS
        || transactions.iter().any(|raw| raw.len() > MAX_PAYLOAD_BYTES)
        || witnesses.len() > MAX_BLOCK_WITNESSES
        || witnesses.windows(2).any(|p| p[0].index >= p[1].index)
        || witnesses
            .iter()
            .any(|w| w.index >= transactions.len() as u64)
    {
        return Err(invalid(
            "hybrid block transaction/witness budget or ordering violation",
        ));
    }
    let mut next = parent.clone();
    let mut registrations = 0;
    let mut index = 0;
    for (n, raw) in transactions.iter().enumerate() {
        let tx = SignedTransaction::decode(raw, spec.chain_id)?;
        if tx.chain_id != Some(spec.chain_id) {
            return Err(invalid(
                "hybrid profile requires chain-protected transactions",
            ));
        }
        let witness = witnesses.get(index).filter(|w| w.index == n as u64);
        if witness.is_some() {
            index += 1;
        }
        if let Some(w) = witness {
            verify_transaction_witness(
                parent,
                &w.envelope(raw.clone(), parent.identity().clone())?,
                number,
            )?;
        }
        if let Some(binding) = registration_binding(&tx)? {
            registrations += 1;
            if registrations > MAX_REGISTRATIONS_PER_BLOCK
                || witness.is_none()
                || binding.effective_height <= number
            {
                return Err(invalid("registration requires a future effective height, a complete transaction witness and a bounded count"));
            }
            next.apply(binding, number)?;
        } else if number >= profile.activation_height && witness.is_none() {
            return Err(invalid("mandatory hybrid transaction witness missing"));
        }
    }
    Ok(next)
}
pub fn verify_registry_block(
    spec: &crate::ChainSpec,
    parent: &super::KeyRegistry,
    block: &crate::Block,
) -> crate::Result<super::KeyRegistry> {
    let extra = crate::shieldbft::ExtraData::decode(&block.header.extra_data)?;
    let auth = BlockAuthentication::decode(
        extra
            .hybrid
            .as_deref()
            .ok_or_else(|| invalid("hybrid header extension missing"))?,
    )?;
    if auth.parent_root != parent.digest()? {
        return Err(invalid("parent registry root mismatch"));
    }
    let next = transition_registry(
        spec,
        parent,
        block.header.number,
        &block.transactions,
        &auth.witnesses,
    )?;
    if auth.registry_root != next.digest()? {
        return Err(invalid("post-block registry root mismatch"));
    }
    Ok(next)
}
