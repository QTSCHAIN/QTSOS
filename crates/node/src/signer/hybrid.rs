//! PQ keys stay in the authority; only authenticated finalized blocks advance key history.
use super::*;
use qtsos_protocol::{auth::*, safe_rlp as r, shieldbft::ExtraData, Block, Header};
pub(super) fn enabled(spec: &ChainSpec) -> bool {
    spec.hybrid
        .as_ref()
        .is_some_and(|p| p.consensus_activation_height.is_some())
}
pub(super) fn initial_registry(spec: &ChainSpec) -> Result<Option<String>> {
    if !enabled(spec) {
        return Ok(None);
    }
    let p = spec
        .hybrid
        .as_ref()
        .ok_or_else(|| error("missing consensus profile"))?;
    Ok(Some(String::from_utf8(
        KeyRegistry::from_genesis(
            ChainIdentity {
                genesis_hash: spec.genesis.hash()?,
                chain_id: spec.chain_id,
            },
            p.genesis_keys.clone(),
        )?
        .to_json()?,
    )?))
}
pub(super) fn registry(state: &AuthorityState, spec: &ChainSpec) -> Result<Option<KeyRegistry>> {
    if !enabled(spec) {
        if state.hybrid_registry.is_some() {
            return Err(error("unexpected signer registry"));
        }
        return Ok(None);
    }
    let registry = KeyRegistry::from_json(
        state
            .hybrid_registry
            .as_ref()
            .ok_or_else(|| error("signer registry checkpoint missing"))?
            .as_bytes(),
    )?;
    let profile = spec
        .hybrid
        .as_ref()
        .ok_or_else(|| error("profile missing"))?;
    if registry.identity().genesis_hash != spec.genesis.hash()?
        || registry.identity().chain_id != spec.chain_id
        || registry.genesis_keys() != profile.genesis_keys
    {
        return Err(error("signer registry identity mismatch"));
    }
    let head = Header::decode(&hex::decode(&state.head)?)?;
    let expected = if head.number == 0 {
        KeyRegistry::from_genesis(registry.identity().clone(), profile.genesis_keys.clone())?
            .digest()?
    } else {
        BlockAuthentication::decode(
            ExtraData::decode(&head.extra_data)?
                .hybrid
                .as_deref()
                .ok_or_else(|| error("head registry commitment missing"))?,
        )?
        .registry_root
    };
    if registry.digest()? != expected {
        return Err(error("signer registry differs from finalized head"));
    }
    Ok(Some(registry))
}
pub(super) fn load_key(spec: &ChainSpec, args: &PqKeyArgs) -> Result<Option<Mldsa65Secret>> {
    match (enabled(spec),&args.pq_keystore,&args.pq_password_file) {
        (true,Some(key),Some(pass))=>Ok(Some(crate::auth::keystore::load(key,&wallet::password(pass)?)?)),
        (false,None,None)=>Ok(None),
        _=>Err(error("hybrid consensus requires an independent PQ keystore/password pair; legacy signer profiles do not accept PQ keys")),
    }
}
pub(super) fn check_key(
    state: &AuthorityState,
    spec: &ChainSpec,
    key: Option<&Mldsa65Secret>,
) -> Result<()> {
    if let Some(registry) = registry(state, spec)? {
        let key =
            key.ok_or_else(|| error("PQ key unavailable; classical-only fallback is forbidden"))?;
        match registry.key_at(state.journal.signer, state.journal.height) {
            Ok((_, public)) if key.public_key() == public => {}
            Err(_) if !state.validators.validators.contains(&state.journal.signer) => {}
            _ => {
                return Err(error(
                    "PQ key differs from the active chain-anchored signer key",
                ))
            }
        }
    } else if key.is_some() {
        return Err(error("unexpected PQ key"));
    }
    Ok(())
}
pub(super) fn public_epoch(state: &AuthorityState) -> Option<u64> {
    state
        .hybrid_registry
        .as_ref()
        .and_then(|s| KeyRegistry::from_json(s.as_bytes()).ok())
        .and_then(|r| {
            r.key_at(state.journal.signer, state.journal.height)
                .ok()
                .map(|(epoch, _)| epoch)
        })
}
pub(super) fn sign(
    state: &AuthorityState,
    spec: &ChainSpec,
    code: u8,
    payload: &[u8],
    classical: Vec<u8>,
    key: Option<&Mldsa65Secret>,
) -> Result<Vec<u8>> {
    let Some(registry) = registry(state, spec)? else {
        return Ok(classical);
    };
    let key = key.ok_or_else(|| error("PQ key unavailable; signing stopped"))?;
    let root = r::decode(&classical)?;
    let fields = root.list()?;
    let envelope = sign_consensus(
        &registry,
        state.journal.signer,
        state.journal.height,
        u64::from(state.journal.round),
        crate::consensus::codec::purpose(code)?,
        crate::consensus::codec::signature_preimage(code, payload),
        fields[1].bytes()?.to_vec(),
        key,
    )?
    .encode()?;
    let seal = if code == crate::consensus::codec::COMMIT {
        let pc = state
            .journal
            .prepared
            .as_ref()
            .ok_or_else(|| error("commit requires durable prepared proof"))?;
        let block = Block::decode(&hex::decode(&pc.block)?)?;
        let p = r::decode(payload)?;
        let p = p.list()?;
        if block.header.commit_digest()? != pc.hash
            || B256::from(qtsos_protocol::block::fixed::<32>(&p[2])?) != pc.hash
        {
            return Err(error("prepared commit preimage mismatch"));
        }
        sign_consensus(
            &registry,
            state.journal.signer,
            state.journal.height,
            u64::from(state.journal.round),
            Purpose::CommitSeal,
            block.header.commit_preimage()?,
            p[3].bytes()?.to_vec(),
            key,
        )?
        .encode()?
    } else {
        vec![]
    };
    Ok(r::list(&[
        payload.to_vec(),
        fields[1].raw.to_vec(),
        r::bytes(&envelope),
        r::bytes(&seal),
    ]))
}
