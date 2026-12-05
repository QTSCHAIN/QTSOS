use super::*;
use crate::consensus::{
    codec::{self, MessageData, Signed, COMMIT, PREPARE, PROPOSAL, ROUND_CHANGE},
    journal::{Prepared, State},
};
use qtsos_protocol::{safe_rlp as r, shieldbft::ExtraData, Address, Block, Header, QbftVerifier};
use secp256k1::SecretKey;
use std::collections::{BTreeMap, BTreeSet};

fn verifier(
    state: &AuthorityState,
    spec: &ChainSpec,
) -> Result<(QbftVerifier, Header, Vec<Address>)> {
    let mut verifier = QbftVerifier::new(spec.clone())?;
    verifier.snapshot = state.validators.clone();
    verifier.registry = super::hybrid::registry(state, spec)?;
    let parent = Header::decode(&hex::decode(&state.head)?)?;
    let validators = state.validators.validators.iter().copied().collect();
    Ok((verifier, parent, validators))
}
fn prepares(state: &AuthorityState, round: u32, hash: B256, values: &[Signed]) -> Result<()> {
    if values.len() < (2 * state.validators.validators.len()).div_ceil(3) {
        return Err(error("signer prepared certificate lacks quorum"));
    }
    let mut authors = BTreeSet::new();
    for p in values {
        if p.code != PREPARE
            || p.height != state.journal.height
            || p.round != round
            || p.digest != Some(hash)
            || !authors.insert(p.author)
        {
            return Err(error("signer prepared proof mismatch"));
        }
    }
    Ok(())
}
fn prepared(state: &AuthorityState, spec: &ChainSpec, pc: &Prepared) -> Result<()> {
    let (verifier, parent, validators) = verifier(state, spec)?;
    let block = Block::decode(&hex::decode(&pc.block)?)?;
    verifier.verify_proposal(&parent, &block)?;
    if block.header.commit_digest()? != pc.hash
        || ExtraData::decode(&block.header.extra_data)?.round != u64::from(pc.round)
    {
        return Err(error("signer prepared block mismatch"));
    }
    let votes = pc
        .prepares
        .iter()
        .map(|raw| Ok(decode(state, spec, PREPARE, &hex::decode(raw)?, &validators)?.signed))
        .collect::<Result<Vec<_>>>()?;
    prepares(state, pc.round, pc.hash, &votes)
}
pub(super) fn progress(state: &AuthorityState, spec: &ChainSpec, next: &State) -> Result<()> {
    let old = &state.journal;
    if next.format != old.format
        || next.genesis != old.genesis
        || next.chain_id != old.chain_id
        || next.signer != old.signer
        || next.height != old.height
        || next.parent != old.parent
        || next.round < old.round
        || next.round > old.round.saturating_add(64)
        || next.votes.len() > 128
        || next.votes.contains_key(&Address::ZERO)
    {
        return Err(error(
            "signer progress identity/height/round rollback rejected",
        ));
    }
    let mut records = old.records.clone();
    records.retain(|_, record| record.round.saturating_add(1) >= next.round);
    if records != next.records {
        return Err(error(
            "signer records cannot be removed or replaced by a client",
        ));
    }
    if let Some(previous) = &old.prepared {
        if next.prepared.as_ref().is_none_or(|pc| {
            pc.round < previous.round || (pc.round == previous.round && pc != previous)
        }) {
            return Err(error("signer prepared lock rollback rejected"));
        }
    }
    if let Some(pc) = &next.prepared {
        if pc.round > next.round {
            return Err(error("signer prepared round ahead of progress"));
        }
        prepared(state, spec, pc)?;
    }
    Ok(())
}
fn proposal(state: &AuthorityState, spec: &ChainSpec, message: &MessageData) -> Result<B256> {
    let (verifier, parent, validators) = verifier(state, spec)?;
    let signed = &message.signed;
    let block = message
        .block
        .as_ref()
        .ok_or_else(|| error("proposal block missing"))?;
    if signed.height != state.journal.height
        || signed.round != state.journal.round
        || signed.author != crate::consensus::engine::proposer(&parent, &validators, signed.round)?
        || ExtraData::decode(&block.header.extra_data)?.round != u64::from(signed.round)
    {
        return Err(error("signer proposal author/height/round mismatch"));
    }
    verifier.verify_proposal(&parent, block)?;
    if signed.round == 0 {
        if !message.changes.is_empty()
            || !message.prepares.is_empty()
            || block.header.beneficiary != signed.author
        {
            return Err(error("invalid round-zero proposal proof"));
        }
    } else {
        if message.changes.len() < (2 * validators.len()).div_ceil(3) {
            return Err(error("proposal lacks round-change quorum"));
        }
        let mut metadata = BTreeMap::new();
        for rc in &message.changes {
            if rc.height != signed.height || rc.round != signed.round {
                return Err(error("round-change proof mismatch"));
            }
            if let Some((round, hash)) = rc.prepared {
                if metadata
                    .insert(round, hash)
                    .is_some_and(|previous| previous != hash)
                {
                    return Err(error("conflicting prepared metadata"));
                }
            }
        }
        if let Some((&round, &hash)) = metadata.last_key_value() {
            prepares(state, round, hash, &message.prepares)?;
            if qtsos_chain::replace_round(block, u64::from(round), Vec::new())?
                .header
                .commit_digest()?
                != hash
            {
                return Err(error("proposal changed highest prepared value"));
            }
        } else if !message.prepares.is_empty() || block.header.beneficiary != signed.author {
            return Err(error("invalid unprepared proposal proof"));
        }
    }
    Ok(block.header.commit_digest()?)
}
pub(super) fn approve(state: &AuthorityState, spec: &ChainSpec, raw: &[u8]) -> Result<B256> {
    let validators = state
        .validators
        .validators
        .iter()
        .copied()
        .collect::<Vec<_>>();
    proposal(
        state,
        spec,
        &decode(state, spec, PROPOSAL, raw, &validators)?,
    )
}
pub(super) fn message(
    state: &AuthorityState,
    spec: &ChainSpec,
    key: &SecretKey,
    code: u8,
    template: &[u8],
    pq: Option<&qtsos_protocol::auth::Mldsa65Secret>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    if !matches!(code, PROPOSAL | PREPARE | COMMIT | ROUND_CHANGE) {
        return Err(error("only typed ShieldBFT messages may be signed"));
    }
    let root = r::decode(template)?;
    let outer = root.list()?;
    let main = if matches!(code, PROPOSAL | ROUND_CHANGE) {
        outer
            .first()
            .ok_or_else(|| error("empty signing template"))?
    } else {
        &root
    };
    let fields = main.list()?;
    if fields.len() != 2 || fields[1].bytes()? != [0; 65] {
        return Err(error("invalid unsigned signing template"));
    }
    let original = fields[0].raw.to_vec();
    let p = fields[0].list()?;
    if p.len() < 3
        || p[0].u64()? != state.journal.height
        || p[1].u64()? != u64::from(state.journal.round)
    {
        return Err(error("signer refuses historical/future height or round"));
    }
    if !state.validators.validators.contains(&state.journal.signer) {
        return Err(error("signer is not an active validator"));
    }
    let payload = if code == COMMIT {
        if p.len() != 4 || !p[3].bytes()?.is_empty() {
            return Err(error("commit seal is created only inside the signer"));
        }
        let digest = B256::from(qtsos_protocol::block::fixed::<32>(&p[2])?);
        r::list(&[
            p[0].raw.to_vec(),
            p[1].raw.to_vec(),
            p[2].raw.to_vec(),
            r::bytes(&wallet::sign_digest(key, digest)),
        ])
    } else {
        original.clone()
    };
    let signed = super::hybrid::sign(
        state,
        spec,
        code,
        &payload,
        codec::encode_signed(code, &payload, key),
        pq,
    )?;
    let raw = if matches!(code, PROPOSAL | ROUND_CHANGE) {
        let mut fields = vec![signed];
        fields.extend(outer[1..].iter().map(|v| v.raw.to_vec()));
        r::list(&fields)
    } else {
        signed
    };
    let validators = state
        .validators
        .validators
        .iter()
        .copied()
        .collect::<Vec<_>>();
    let message = decode(state, spec, code, &raw, &validators)?;
    match code {
        PROPOSAL => {
            proposal(state, spec, &message)?;
        }
        PREPARE | COMMIT => {
            if state.approved
                != message
                    .signed
                    .digest
                    .map(|hash| (state.journal.round, hash))
            {
                return Err(error("vote does not match the approved proposal"));
            }
            if code == COMMIT {
                if state.journal.prepared.as_ref().is_none_or(|pc| {
                    pc.round != state.journal.round || Some(pc.hash) != message.signed.digest
                }) {
                    return Err(error("commit requires a durable prepared certificate"));
                }
                let id = format!("{}:{PREPARE}", state.journal.round);
                let own = state
                    .journal
                    .records
                    .get(&id)
                    .ok_or_else(|| error("commit requires own durable prepare"))?;
                if decode(
                    state,
                    spec,
                    PREPARE,
                    &hex::decode(&own.message)?,
                    &validators,
                )?
                .signed
                .digest
                    != message.signed.digest
                {
                    return Err(error("commit differs from own prepare"));
                }
            }
        }
        ROUND_CHANGE => {
            let expected = state
                .journal
                .prepared
                .as_ref()
                .map(|pc| (pc.round, pc.hash));
            if message.signed.prepared != expected {
                return Err(error("round-change cannot erase prepared lock"));
            }
            match (expected, message.block.as_ref()) {
                (Some((round, hash)), Some(block)) => {
                    let pc = Prepared {
                        round,
                        hash,
                        block: hex::encode(&block.raw),
                        prepares: message
                            .prepares
                            .iter()
                            .map(|p| hex::encode(&p.raw))
                            .collect(),
                    };
                    prepared(state, spec, &pc)?;
                }
                (None, None) if message.prepares.is_empty() => {}
                _ => return Err(error("round-change prepared proof mismatch")),
            }
        }
        _ => return Err(error("unsupported signer message")),
    }
    Ok((original, raw))
}

fn decode(
    state: &AuthorityState,
    spec: &ChainSpec,
    code: u8,
    raw: &[u8],
    validators: &[Address],
) -> Result<MessageData> {
    codec::decode_for(
        spec,
        super::hybrid::registry(state, spec)?.as_ref(),
        code,
        raw,
        validators,
    )
}
