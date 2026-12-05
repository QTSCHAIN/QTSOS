//! Consensus witnesses use the same hybrid envelope and an explicit commit-seal purpose.
use super::*;
use crate::{invalid, safe_rlp as r, shieldbft::ExtraData, Address, Header, Result};
#[derive(Clone, Debug)]
pub struct ConsensusSeal {
    pub epoch: u64,
    pub signature: Vec<u8>,
}
impl ConsensusSeal {
    pub(crate) fn decode_list(item: &r::Item<'_>) -> Result<Vec<Self>> {
        let list = item.list()?;
        if list.len() > 128 {
            return Err(invalid("hybrid commit certificate count limit"));
        }
        list.iter()
            .map(|item| {
                let f = item.list()?;
                if f.len() != 2
                    || f[0].u64()? == 0
                    || f[1].bytes()?.len() != ML_DSA_65_SIGNATURE_BYTES
                {
                    return Err(invalid("malformed hybrid commit seal"));
                }
                Ok(Self {
                    epoch: f[0].u64()?,
                    signature: f[1].bytes()?.to_vec(),
                })
            })
            .collect()
    }
    pub(crate) fn encode_list(seals: &[Self]) -> Vec<u8> {
        r::list(
            &seals
                .iter()
                .map(|p| r::list(&[r::number(p.epoch), r::bytes(&p.signature)]))
                .collect::<Vec<_>>(),
        )
    }
    pub fn envelope(
        &self,
        registry: &KeyRegistry,
        header: &Header,
        signer: Address,
        classical: Vec<u8>,
    ) -> Result<HybridEnvelope> {
        Ok(HybridEnvelope {
            version: 1,
            suite: ML_DSA_65_SUITE,
            context: AuthenticationContext {
                genesis_hash: registry.identity().genesis_hash,
                chain_id: registry.identity().chain_id,
                protocol_version: 1,
                height: header.number,
                round: ExtraData::decode(&header.extra_data)?.round,
                purpose: Purpose::CommitSeal.id(),
                signer,
                key_epoch: self.epoch,
            },
            valid_until: header.number,
            payload: header.commit_preimage()?,
            classical_signature: classical,
            pq_signature: self.signature.clone(),
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub fn sign_consensus(
    registry: &KeyRegistry,
    signer: Address,
    height: u64,
    round: u64,
    purpose: Purpose,
    payload: Vec<u8>,
    classical: Vec<u8>,
    key: &Mldsa65Secret,
) -> Result<HybridEnvelope> {
    if purpose == Purpose::Transaction {
        return Err(invalid("consensus signer cannot authorize transactions"));
    }
    let (epoch, public) = registry.key_at(signer, height)?;
    if key.public_key() != public {
        return Err(invalid(
            "PQ signer key does not match the active chain-anchored epoch",
        ));
    }
    HybridEnvelope::sign(
        AuthenticationContext {
            genesis_hash: registry.identity().genesis_hash,
            chain_id: registry.identity().chain_id,
            protocol_version: 1,
            height,
            round,
            purpose: purpose.id(),
            signer,
            key_epoch: epoch,
        },
        height,
        payload,
        classical,
        key,
    )
}
pub fn verify_commit_certificate(
    header: &Header,
    extra: &ExtraData,
    registry: &KeyRegistry,
    activation: u64,
) -> Result<()> {
    let seals = extra
        .consensus_seals
        .as_ref()
        .ok_or_else(|| invalid("hybrid commit certificate absent"))?;
    if header.number < activation && seals.is_empty() {
        return Ok(());
    }
    if seals.len() != extra.seals.len() {
        return Err(invalid(
            "hybrid commit certificate must cover every classical seal",
        ));
    }
    let hash = header.commit_digest()?;
    for (proof, classical) in seals.iter().zip(&extra.seals) {
        let signer = crate::shieldbft::recover_address(hash, classical)?;
        proof
            .envelope(registry, header, signer, classical.clone())?
            .verify_at(
                registry,
                HybridPolicy {
                    activation_height: 0,
                    suite_id: ML_DSA_65_SUITE,
                },
                header.number,
                Purpose::CommitSeal,
                extra.round,
            )?;
    }
    Ok(())
}
