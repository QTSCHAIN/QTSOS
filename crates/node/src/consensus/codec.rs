//! Besu 26.2.0 istanbul/100 QBFT payloads. Outer authorization precedes proof/block processing.
use crate::{error, wallet, Result};
use qtsos_protocol::{keccak256, safe_rlp as r, Address, Block, B256};
use secp256k1::{
    ecdsa::{RecoverableSignature, RecoveryId, Signature},
    Message, SecretKey, SECP256K1,
};
use std::collections::BTreeSet;

pub const PROPOSAL: u8 = 0x12;
pub const PREPARE: u8 = 0x13;
pub const COMMIT: u8 = 0x14;
pub const ROUND_CHANGE: u8 = 0x15;
pub const MAX_MESSAGE: usize = crate::resources::P2P_PAYLOAD_MAX;
pub fn peek_height(code: u8, raw: &[u8]) -> Result<u64> {
    if raw.len() > MAX_MESSAGE {
        return Err(error("ShieldBFT message resource limit"));
    }
    let item = r::decode(raw)?;
    let fields = item.list()?;
    let signed = if matches!(code, PROPOSAL | ROUND_CHANGE) {
        fields
            .first()
            .ok_or_else(|| error("empty consensus wrapper"))?
    } else {
        &item
    };
    signed
        .list()?
        .first()
        .ok_or_else(|| error("empty signed payload"))?
        .list()?
        .first()
        .ok_or_else(|| error("missing consensus height"))?
        .u64()
        .map_err(Into::into)
}
#[derive(Clone, Debug)]
pub struct Signed {
    pub code: u8,
    pub height: u64,
    pub round: u32,
    pub author: Address,
    pub raw: Vec<u8>,
    pub digest: Option<B256>,
    pub seal: Option<Vec<u8>>,
    pub prepared: Option<(u32, B256)>,
    pub commit_hybrid: Option<qtsos_protocol::auth::ConsensusSeal>,
}
#[derive(Clone, Debug)]
pub struct MessageData {
    pub signed: Signed,
    pub block: Option<Block>,
    pub changes: Vec<Signed>,
    pub prepares: Vec<Signed>,
}
pub fn signature_preimage(code: u8, payload: &[u8]) -> Vec<u8> {
    r::list(&[r::number(u64::from(code)), payload.to_vec()])
}
pub fn signature_hash(code: u8, payload: &[u8]) -> B256 {
    keccak256(signature_preimage(code, payload))
}
pub fn encode_signed(code: u8, payload: &[u8], key: &SecretKey) -> Vec<u8> {
    r::list(&[
        payload.to_vec(),
        r::bytes(&wallet::sign_digest(key, signature_hash(code, payload))),
    ])
}
fn recover(hash: B256, raw: &[u8], low_s: bool) -> Result<Address> {
    if raw.len() != 65 || raw[64] > 1 {
        return Err(error("invalid ShieldBFT signature length/recovery id"));
    }
    if low_s {
        let original = Signature::from_compact(&raw[..64])?;
        let mut normalized = original;
        normalized.normalize_s();
        if normalized != original {
            return Err(error("ShieldBFT message signature is not low-S"));
        }
    }
    let signature =
        RecoverableSignature::from_compact(&raw[..64], RecoveryId::try_from(i32::from(raw[64]))?)?;
    let key = SECP256K1
        .recover_ecdsa(&Message::from_digest(hash.0), &signature)?
        .serialize_uncompressed();
    Ok(Address::from_slice(&keccak256(&key[1..]).as_slice()[12..]))
}
pub fn seal_author(hash: B256, seal: &[u8]) -> Result<Address> {
    recover(hash, seal, false)
}
fn round(item: &r::Item<'_>) -> Result<u32> {
    let n = item.u64()?;
    if n > i32::MAX as u64 {
        return Err(error("ShieldBFT round exceeds signed int"));
    }
    Ok(n as u32)
}
fn digest(item: &r::Item<'_>) -> Result<B256> {
    Ok(qtsos_protocol::block::fixed::<32>(item)?.into())
}
fn signed(code: u8, item: &r::Item<'_>, validators: &[Address]) -> Result<Signed> {
    let f = item.list()?;
    if !matches!(f.len(), 2 | 4) {
        return Err(error("ShieldBFT signed payload requires two fields"));
    }
    let author = recover(signature_hash(code, f[0].raw), f[1].bytes()?, true)?;
    if !validators.contains(&author) {
        return Err(error("ShieldBFT message author is not an active validator"));
    }
    let p = f[0].list()?;
    let required = if code == COMMIT || code == PROPOSAL {
        4
    } else {
        3
    };
    if p.len() != required {
        return Err(error("ShieldBFT payload field count mismatch"));
    }
    let height = p[0].u64()?;
    let target = round(&p[1])?;
    let mut out = Signed {
        code,
        height,
        round: target,
        author,
        raw: item.raw.to_vec(),
        digest: None,
        seal: None,
        prepared: None,
        commit_hybrid: None,
    };
    match code {
        PROPOSAL => {
            if !p[3].bytes()?.is_empty() {
                return Err(error("block access lists are outside the London profile"));
            }
        }
        PREPARE => out.digest = Some(digest(&p[2])?),
        COMMIT => {
            let hash = digest(&p[2])?;
            let seal = p[3].bytes()?;
            if seal_author(hash, seal)? != author {
                return Err(error("ShieldBFT commit seal author mismatch"));
            }
            out.digest = Some(hash);
            out.seal = Some(seal.to_vec());
        }
        ROUND_CHANGE => {
            let meta = p[2].list()?;
            if target == 0 {
                return Err(error("round change must target a positive round"));
            }
            match meta.len() {
                0 => {}
                2 => {
                    let old = round(&meta[0])?;
                    if old >= target {
                        return Err(error("prepared round must precede round-change target"));
                    }
                    out.prepared = Some((old, digest(&meta[1])?));
                }
                _ => return Err(error("invalid prepared metadata")),
            }
        }
        _ => return Err(error("unsupported ShieldBFT message")),
    }
    if f.len() == 4 {
        let e = qtsos_protocol::auth::HybridEnvelope::decode(f[2].bytes()?)?;
        if e.payload != signature_preimage(code, f[0].raw)
            || e.classical_signature != f[1].bytes()?
            || e.context.height != height
            || e.context.round != u64::from(target)
            || e.context.signer != author
            || e.context.purpose != purpose(code)?.id()
        {
            return Err(error("hybrid consensus witness context mismatch"));
        }
        if code == COMMIT {
            let seal = qtsos_protocol::auth::HybridEnvelope::decode(f[3].bytes()?)?;
            if Some(keccak256(&seal.payload)) != out.digest
                || Some(&seal.classical_signature) != out.seal.as_ref()
                || seal.context.height != height
                || seal.context.round != u64::from(target)
                || seal.context.signer != author
                || seal.context.purpose != qtsos_protocol::auth::Purpose::CommitSeal.id()
            {
                return Err(error("hybrid commit-seal witness mismatch"));
            }
            out.commit_hybrid = Some(qtsos_protocol::auth::ConsensusSeal {
                epoch: seal.context.key_epoch,
                signature: seal.pq_signature,
            });
        } else if !f[3].bytes()?.is_empty() {
            return Err(error("unexpected commit-seal witness"));
        }
    }
    Ok(out)
}
fn proofs(code: u8, item: &r::Item<'_>, validators: &[Address]) -> Result<Vec<Signed>> {
    let list = item.list()?;
    if list.len() > validators.len() {
        return Err(error("ShieldBFT proof exceeds validator count"));
    }
    let mut authors = BTreeSet::new();
    list.iter()
        .map(|item| {
            let message = signed(code, item, validators)?;
            if !authors.insert(message.author) {
                return Err(error("duplicate ShieldBFT proof author"));
            }
            Ok(message)
        })
        .collect()
}
pub fn decode(code: u8, raw: &[u8], validators: &[Address]) -> Result<MessageData> {
    if raw.len() > MAX_MESSAGE || validators.is_empty() || validators.len() > 128 {
        return Err(error("ShieldBFT message/validator resource limit"));
    }
    let item = r::decode(raw)?;
    let wrapper = item.list()?;
    let main = if matches!(code, PROPOSAL | ROUND_CHANGE) {
        wrapper
            .first()
            .ok_or_else(|| error("empty ShieldBFT wrapper"))?
    } else {
        &item
    };
    let primary = signed(code, main, validators)?;
    let mut out = MessageData {
        signed: primary,
        block: None,
        changes: Vec::new(),
        prepares: Vec::new(),
    };
    match code {
        PROPOSAL => {
            if wrapper.len() != 2 {
                return Err(error("invalid ShieldBFT proposal wrapper"));
            }
            let cert = wrapper[1].list()?;
            if cert.len() != 2 {
                return Err(error("invalid proposal certificate wrapper"));
            }
            // Main author has already been checked; proofs are bounded before recovery.
            out.changes = proofs(ROUND_CHANGE, &cert[0], validators)?;
            out.prepares = proofs(PREPARE, &cert[1], validators)?;
            let p = main.list()?[0].list()?;
            out.block = Some(Block::decode(p[2].raw)?);
        }
        ROUND_CHANGE => {
            if wrapper.len() != 4 || !wrapper[2].bytes()?.is_empty() {
                return Err(error("invalid round-change wrapper/BAL"));
            }
            out.prepares = proofs(PREPARE, &wrapper[3], validators)?;
            if !wrapper[1].list()?.is_empty() {
                out.block = Some(Block::decode(wrapper[1].raw)?);
            }
        }
        PREPARE | COMMIT => {}
        _ => return Err(error("unsupported ShieldBFT message")),
    }
    Ok(out)
}
pub fn proposal_payload(height: u64, round: u32, block: &Block) -> Vec<u8> {
    r::list(&[
        r::number(height),
        r::number(u64::from(round)),
        block.raw.clone(),
        r::bytes(&[]),
    ])
}
pub fn prepare_payload(height: u64, round: u32, hash: B256) -> Vec<u8> {
    r::list(&[
        r::number(height),
        r::number(u64::from(round)),
        r::bytes(hash.as_slice()),
    ])
}
pub fn commit_payload(height: u64, round: u32, hash: B256, key: &SecretKey) -> Vec<u8> {
    r::list(&[
        r::number(height),
        r::number(u64::from(round)),
        r::bytes(hash.as_slice()),
        r::bytes(&wallet::sign_digest(key, hash)),
    ])
}
pub fn unsigned_commit_payload(height: u64, round: u32, hash: B256) -> Vec<u8> {
    r::list(&[
        r::number(height),
        r::number(u64::from(round)),
        r::bytes(hash.as_slice()),
        r::bytes(&[]),
    ])
}
pub fn change_payload(height: u64, round: u32, prepared: Option<(u32, B256)>) -> Vec<u8> {
    let metadata = prepared
        .map(|(r, h)| vec![r::number(u64::from(r)), r::bytes(h.as_slice())])
        .unwrap_or_default();
    r::list(&[
        r::number(height),
        r::number(u64::from(round)),
        r::list(&metadata),
    ])
}
pub fn proposal(signed: &[u8], changes: &[Signed], prepares: &[Signed]) -> Vec<u8> {
    r::list(&[
        signed.to_vec(),
        r::list(&[
            r::list(&changes.iter().map(|m| m.raw.clone()).collect::<Vec<_>>()),
            r::list(&prepares.iter().map(|m| m.raw.clone()).collect::<Vec<_>>()),
        ]),
    ])
}
pub fn change(signed: &[u8], block: Option<&Block>, prepares: &[Signed]) -> Vec<u8> {
    r::list(&[
        signed.to_vec(),
        block.map(|b| b.raw.clone()).unwrap_or_else(|| r::list(&[])),
        r::bytes(&[]),
        r::list(&prepares.iter().map(|m| m.raw.clone()).collect::<Vec<_>>()),
    ])
}

pub fn purpose(code: u8) -> Result<qtsos_protocol::auth::Purpose> {
    use qtsos_protocol::auth::Purpose;
    match code {
        PROPOSAL => Ok(Purpose::Proposal),
        PREPARE => Ok(Purpose::Prepare),
        COMMIT => Ok(Purpose::Commit),
        ROUND_CHANGE => Ok(Purpose::RoundChange),
        _ => Err(error("unsupported consensus purpose")),
    }
}
/// Every acceptance path, including embedded prepared/round-change proofs, crosses this interface.
pub fn decode_for(
    spec: &qtsos_protocol::ChainSpec,
    registry: Option<&qtsos_protocol::auth::KeyRegistry>,
    code: u8,
    raw: &[u8],
    validators: &[Address],
) -> Result<MessageData> {
    use qtsos_protocol::auth::{HybridEnvelope, HybridPolicy, ML_DSA_65_SUITE};
    let out = decode(code, raw, validators)?;
    let activation = spec
        .hybrid
        .as_ref()
        .and_then(|p| p.consensus_activation_height);
    for signed in std::iter::once(&out.signed)
        .chain(&out.changes)
        .chain(&out.prepares)
    {
        let root = r::decode(&signed.raw)?;
        let fields = root.list()?;
        match (activation, fields.len()) {
            (None, 2) => {}
            (None, _) => {
                return Err(error(
                    "hybrid consensus witnesses are outside this chain profile",
                ))
            }
            (Some(height), 2) if signed.height < height => {}
            (Some(_), 4) => {
                let registry =
                    registry.ok_or_else(|| error("missing trusted consensus registry"))?;
                HybridEnvelope::decode(fields[2].bytes()?)?.verify_at(
                    registry,
                    HybridPolicy {
                        activation_height: 0,
                        suite_id: ML_DSA_65_SUITE,
                    },
                    signed.height,
                    purpose(signed.code)?,
                    u64::from(signed.round),
                )?;
                if signed.code == COMMIT {
                    HybridEnvelope::decode(fields[3].bytes()?)?.verify_at(
                        registry,
                        HybridPolicy {
                            activation_height: 0,
                            suite_id: ML_DSA_65_SUITE,
                        },
                        signed.height,
                        qtsos_protocol::auth::Purpose::CommitSeal,
                        u64::from(signed.round),
                    )?;
                }
            }
            _ => return Err(error("mandatory hybrid consensus witness missing")),
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod hybrid_protocol_tests {
    use super::*;
    use qtsos_protocol::{auth::*, shieldbft::ExtraData, ChainSpec};
    use serde_json::{json, Value};
    pub(crate) fn fixture(
        activation: u64,
    ) -> (
        tempfile::TempDir,
        qtsos_chain::Chain,
        SecretKey,
        Mldsa65Secret,
    ) {
        let keys = crate::test_support::keys(1);
        let pq = Mldsa65Secret::from_seed(&[11; 32]);
        let mut value: Value =
            serde_json::from_slice(&crate::test_support::genesis_json(&keys, json!({}), 3))
                .unwrap();
        let profile = HybridConfig {
            version: 2,
            suite: 1,
            activation_height: 1,
            consensus_activation_height: Some(activation),
            genesis_keys: vec![GenesisKey {
                signer: crate::test_support::address(&keys[0]),
                public_key: pq.public_key(),
            }],
        };
        let mut extra = ExtraData::decode(
            &hex::decode(
                value["extraData"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("0x"),
            )
            .unwrap(),
        )
        .unwrap();
        extra.hybrid = Some(profile.genesis_extension().unwrap());
        extra.consensus_seals = Some(vec![]);
        value["extraData"] = json!(format!("0x{}", hex::encode(extra.encode())));
        value["config"]["qtsHybrid"] = serde_json::to_value(profile).unwrap();
        let spec = ChainSpec::from_json(&serde_json::to_vec(&value).unwrap()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let chain = qtsos_chain::Chain::open(root.path(), spec).unwrap();
        (root, chain, SecretKey::from_slice(&[1; 32]).unwrap(), pq)
    }
    fn sign(
        chain: &qtsos_chain::Chain,
        key: &SecretKey,
        pq: &Mldsa65Secret,
        code: u8,
        payload: &[u8],
        commit: &[u8],
    ) -> Vec<u8> {
        let signed = encode_signed(code, payload, key);
        let root = r::decode(&signed).unwrap();
        let fields = root.list().unwrap();
        let p = r::decode(payload).unwrap();
        let p = p.list().unwrap();
        let e = sign_consensus(
            chain.hybrid_registry().unwrap(),
            wallet::address(key),
            p[0].u64().unwrap(),
            p[1].u64().unwrap(),
            purpose(code).unwrap(),
            signature_preimage(code, payload),
            fields[1].bytes().unwrap().to_vec(),
            pq,
        )
        .unwrap()
        .encode()
        .unwrap();
        r::list(&[
            payload.to_vec(),
            fields[1].raw.to_vec(),
            r::bytes(&e),
            r::bytes(commit),
        ])
    }
    fn wrap(code: u8, signed: &[u8]) -> Vec<u8> {
        match code {
            PROPOSAL => proposal(signed, &[], &[]),
            ROUND_CHANGE => change(signed, None, &[]),
            _ => signed.to_vec(),
        }
    }
    #[test]
    fn every_consensus_phase_requires_both_signatures_and_commit_seals_have_a_separate_domain() {
        let (_root, chain, key, pq) = fixture(1);
        let block = chain
            .build_proposal(wallet::address(&key), 0, 3, None, vec![])
            .unwrap();
        let hash = block.header.commit_digest().unwrap();
        let seal = wallet::sign_digest(&key, hash);
        let commit = sign_consensus(
            chain.hybrid_registry().unwrap(),
            wallet::address(&key),
            1,
            0,
            Purpose::CommitSeal,
            block.header.commit_preimage().unwrap(),
            seal,
            &pq,
        )
        .unwrap()
        .encode()
        .unwrap();
        for (code, payload) in [
            (PROPOSAL, proposal_payload(1, 0, &block)),
            (PREPARE, prepare_payload(1, 0, hash)),
            (COMMIT, commit_payload(1, 0, hash, &key)),
            (ROUND_CHANGE, change_payload(1, 1, None)),
        ] {
            let signed = sign(
                &chain,
                &key,
                &pq,
                code,
                &payload,
                if code == COMMIT { &commit } else { &[] },
            );
            let check = |raw: &[u8]| {
                decode_for(
                    chain.spec(),
                    chain.hybrid_registry(),
                    code,
                    raw,
                    &chain.pending_validators(),
                )
            };
            assert!(check(&wrap(code, &signed)).is_ok());
            let root = r::decode(&signed).unwrap();
            let f = root.list().unwrap();
            let bare = r::list(&[f[0].raw.to_vec(), f[1].raw.to_vec()]);
            assert!(check(&wrap(code, &bare)).is_err());
            let mut damaged = f[2].bytes().unwrap().to_vec();
            *damaged.last_mut().unwrap() ^= 1;
            let corrupt = r::list(&[
                f[0].raw.to_vec(),
                f[1].raw.to_vec(),
                r::bytes(&damaged),
                f[3].raw.to_vec(),
            ]);
            assert!(decode(code, &wrap(code, &corrupt), &chain.pending_validators()).is_ok());
            assert!(check(&wrap(code, &corrupt)).is_err());
            if code == COMMIT {
                let wrong = r::list(&[
                    f[0].raw.to_vec(),
                    f[1].raw.to_vec(),
                    f[2].raw.to_vec(),
                    f[2].raw.to_vec(),
                ]);
                assert!(check(&wrong).is_err());
            }
            let mut identity = chain.hybrid_registry().unwrap().identity().clone();
            identity.chain_id += 1;
            let other = KeyRegistry::from_genesis(
                identity,
                chain.spec().hybrid.as_ref().unwrap().genesis_keys.clone(),
            )
            .unwrap();
            assert!(decode_for(
                chain.spec(),
                Some(&other),
                code,
                &wrap(code, &signed),
                &chain.pending_validators()
            )
            .is_err());
        }
    }
    #[test]
    fn embedded_prepare_and_round_change_proofs_cannot_downgrade_to_classical_authorization() {
        let (_root, chain, key, pq) = fixture(1);
        let block = chain
            .build_proposal(wallet::address(&key), 0, 3, None, vec![])
            .unwrap();
        let prep = sign(
            &chain,
            &key,
            &pq,
            PREPARE,
            &prepare_payload(1, 0, block.header.commit_digest().unwrap()),
            &[],
        );
        let primary = sign(
            &chain,
            &key,
            &pq,
            PROPOSAL,
            &proposal_payload(1, 0, &block),
            &[],
        );
        let p = decode(PREPARE, &prep, &chain.pending_validators())
            .unwrap()
            .signed;
        let valid = proposal(&primary, &[], &[p]);
        assert!(decode_for(
            chain.spec(),
            chain.hybrid_registry(),
            PROPOSAL,
            &valid,
            &chain.pending_validators()
        )
        .is_ok());
        let bare = decode(
            PREPARE,
            &encode_signed(
                PREPARE,
                &prepare_payload(1, 0, block.header.commit_digest().unwrap()),
                &key,
            ),
            &chain.pending_validators(),
        )
        .unwrap()
        .signed;
        assert!(decode_for(
            chain.spec(),
            chain.hybrid_registry(),
            PROPOSAL,
            &proposal(&primary, &[], &[bare]),
            &chain.pending_validators()
        )
        .is_err());
        let rc = decode(
            ROUND_CHANGE,
            &change(
                &encode_signed(ROUND_CHANGE, &change_payload(1, 1, None), &key),
                None,
                &[],
            ),
            &chain.pending_validators(),
        )
        .unwrap()
        .signed;
        assert!(decode_for(
            chain.spec(),
            chain.hybrid_registry(),
            PROPOSAL,
            &proposal(&primary, &[rc], &[]),
            &chain.pending_validators()
        )
        .is_err());
    }
}
