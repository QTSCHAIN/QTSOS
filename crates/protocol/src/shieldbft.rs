use crate::{
    auth::AuthenticationPolicy,
    block::{fixed, Block, Header},
    invalid, keccak256, safe_rlp as r,
    spec::{ChainSpec, BFT_MIX},
    Address, Error, Result, B256, U256,
};
use k256::ecdsa::Signature;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub recipient: Address,
    pub add: bool,
}
#[derive(Clone, Debug)]
pub struct ExtraData {
    pub vanity: Vec<u8>,
    pub validators: Vec<Address>,
    pub vote: Option<Vote>,
    pub round: u64,
    pub seals: Vec<Vec<u8>>,
    pub hybrid: Option<Vec<u8>>,
    pub consensus_seals: Option<Vec<crate::auth::ConsensusSeal>>,
}
impl ExtraData {
    pub fn decode(raw: &[u8]) -> Result<Self> {
        if raw.len() > 1024 * 1024 {
            return Err(invalid("extraData exceeds local 1 MiB limit"));
        }
        let root = r::decode(raw)?;
        let v = root.list()?;
        if !matches!(v.len(), 5..=7) {
            return Err(invalid("ShieldBFT extraData field count is unsupported"));
        }
        let validators = v[1].list()?;
        if validators.len() > 1024 {
            return Err(invalid("validator limit exceeded"));
        }
        let validators = validators
            .iter()
            .map(|x| fixed::<20>(x).map(Address::from))
            .collect::<Result<Vec<_>>>()?;
        let votes = v[2].list()?;
        let vote = match votes.len() {
            0 => None,
            2 => {
                let vote_type = votes[1].bytes()?;
                let add = match vote_type {
                    [0xff] => true,
                    [] | [0] => false,
                    _ => return Err(invalid("invalid ShieldBFT vote type")),
                };
                Some(Vote {
                    recipient: fixed::<20>(&votes[0])?.into(),
                    add,
                })
            }
            _ => return Err(invalid("invalid ShieldBFT vote structure")),
        };
        let round = v[3].u64()?;
        if round > i32::MAX as u64 {
            return Err(invalid("ShieldBFT round exceeds signed int range"));
        }
        let seals = v[4].list()?;
        if seals.len() > 1024 {
            return Err(invalid("seal limit exceeded"));
        }
        let seals = seals
            .iter()
            .map(|s| {
                let b = s.bytes()?;
                if b.len() != 65 {
                    return Err(invalid("commit seal must be 65 bytes"));
                }
                Ok(b.to_vec())
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            vanity: v[0].bytes()?.to_vec(),
            validators,
            vote,
            round,
            seals,
            consensus_seals: if v.len() == 7 {
                Some(crate::auth::ConsensusSeal::decode_list(&v[6])?)
            } else {
                None
            },
            hybrid: if v.len() >= 6 {
                Some(v[5].bytes()?.to_vec())
            } else {
                None
            },
        })
    }
    pub fn encode(&self) -> Vec<u8> {
        let vals = r::list(
            &self
                .validators
                .iter()
                .map(|v| r::bytes(v.as_slice()))
                .collect::<Vec<_>>(),
        );
        let vote = match &self.vote {
            Some(v) => r::list(&[
                r::bytes(v.recipient.as_slice()),
                r::bytes(if v.add { &[0xff] } else { &[] }),
            ]),
            None => r::list(&[]),
        };
        let seals = r::list(&self.seals.iter().map(|v| r::bytes(v)).collect::<Vec<_>>());
        let mut fields = vec![
            r::bytes(&self.vanity),
            vals,
            vote,
            r::number(self.round),
            seals,
        ];
        if let Some(bytes) = &self.hybrid {
            fields.push(r::bytes(bytes));
        }
        if let Some(seals) = &self.consensus_seals {
            fields.push(crate::auth::ConsensusSeal::encode_list(seals));
        }
        r::list(&fields)
    }
}

pub fn recover_address(digest: B256, seal: &[u8]) -> Result<Address> {
    if seal.len() != 65 || seal[64] > 1 {
        return Err(invalid("invalid secp256k1 seal or recovery id"));
    }
    let mut signature =
        Signature::from_slice(&seal[..64]).map_err(|_| invalid("invalid secp256k1 scalar"))?;
    let mut id = seal[64];
    // Besu recovery accepts high-S. k256 recovery normalizes it with the recovery bit flipped.
    if let Some(normalized) = signature.normalize_s() {
        signature = normalized;
        id ^= 1;
    }
    let recid = secp256k1::ecdsa::RecoveryId::try_from(i32::from(id))
        .map_err(|_| invalid("invalid recovery id"))?;
    let signature =
        secp256k1::ecdsa::RecoverableSignature::from_compact(&signature.to_bytes(), recid)
            .map_err(|_| invalid("invalid secp256k1 scalar"))?;
    let key = secp256k1::SECP256K1
        .recover_ecdsa(&secp256k1::Message::from_digest(digest.0), &signature)
        .map_err(|_| invalid("commit signature recovery failed"))?;
    let point = key.serialize_uncompressed();
    let hash = keccak256(&point[1..]);
    Ok(Address::from_slice(&hash.as_slice()[12..]))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ValidatorSnapshot {
    pub validators: BTreeSet<Address>,
    pub add_votes: BTreeMap<Address, BTreeSet<Address>>,
    pub drop_votes: BTreeMap<Address, BTreeSet<Address>>,
}
impl ValidatorSnapshot {
    pub fn genesis(header: &Header) -> Result<Self> {
        let extra = ExtraData::decode(&header.extra_data)?;
        if extra.validators.is_empty() || extra.validators.windows(2).any(|p| p[0] >= p[1]) {
            return Err(invalid(
                "genesis validators must be nonempty, sorted and unique",
            ));
        }
        Ok(Self {
            validators: extra.validators.into_iter().collect(),
            add_votes: BTreeMap::new(),
            drop_votes: BTreeMap::new(),
        })
    }
    fn apply(&mut self, header: &Header, extra: &ExtraData, epoch: u64) {
        if header.number.is_multiple_of(epoch) {
            self.add_votes.clear();
            self.drop_votes.clear();
            return;
        }
        if let Some(vote) = &extra.vote {
            let (target, opposite) = if vote.add {
                (&mut self.add_votes, &mut self.drop_votes)
            } else {
                (&mut self.drop_votes, &mut self.add_votes)
            };
            if let Some(voters) = opposite.get_mut(&vote.recipient) {
                voters.remove(&header.beneficiary);
            }
            let votes = target.entry(vote.recipient).or_default();
            votes.insert(header.beneficiary);
            if votes.len() > self.validators.len() / 2 {
                if vote.add {
                    self.validators.insert(vote.recipient);
                } else {
                    self.validators.remove(&vote.recipient);
                }
                self.add_votes.remove(&vote.recipient);
                self.drop_votes.remove(&vote.recipient);
                if !vote.add {
                    for voters in self
                        .add_votes
                        .values_mut()
                        .chain(self.drop_votes.values_mut())
                    {
                        voters.remove(&vote.recipient);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ValidationReport {
    pub number: u64,
    pub hash: B256,
    pub validator_count: usize,
    pub required_commits: usize,
    pub commit_signers: Vec<Address>,
    pub scope: &'static str,
}

/// Seam for a future protocol engine. One scheduled engine validates each height; never OR engines.
pub trait ConsensusVerifier {
    fn engine_id(&self) -> &'static str;
    fn verify_next(&mut self, parent: &Header, block: &Block) -> Result<ValidationReport>;
}

#[derive(Clone)]
pub struct QbftVerifier {
    pub spec: ChainSpec,
    pub snapshot: ValidatorSnapshot,
    pub authentication: AuthenticationPolicy,
    pub registry: Option<crate::auth::KeyRegistry>,
}
impl QbftVerifier {
    pub fn new(spec: ChainSpec) -> Result<Self> {
        let extension = ExtraData::decode(&spec.genesis.extra_data)?.hybrid;
        match (&spec.hybrid, extension) {
            (None, None) => {}
            (Some(profile), Some(bytes)) if bytes == profile.genesis_extension()? => {}
            _ => return Err(invalid("genesis authentication profile mismatch")),
        }
        let snapshot = ValidatorSnapshot::genesis(&spec.genesis)?;
        let consensus = spec
            .hybrid
            .as_ref()
            .and_then(|p| p.consensus_activation_height);
        let extra = ExtraData::decode(&spec.genesis.extra_data)?;
        if extra.consensus_seals.as_ref().map(|v| v.len()) != consensus.map(|_| 0) {
            return Err(invalid("genesis consensus certificate profile mismatch"));
        }
        let registry = spec
            .hybrid
            .as_ref()
            .map(|p| {
                crate::auth::KeyRegistry::from_genesis(
                    crate::auth::ChainIdentity {
                        chain_id: spec.chain_id,
                        genesis_hash: spec.genesis.hash()?,
                    },
                    p.genesis_keys.clone(),
                )
            })
            .transpose()?;
        if consensus.is_some() {
            if snapshot.validators.len() > 128 {
                return Err(invalid("hybrid consensus validator limit exceeded"));
            }
            for validator in &snapshot.validators {
                registry
                    .as_ref()
                    .ok_or_else(|| invalid("missing consensus registry"))?
                    .key_at(*validator, 1)?;
            }
        }

        Ok(Self {
            spec,
            snapshot,
            authentication: AuthenticationPolicy::Legacy,
            registry,
        })
    }
    pub fn verify_header(&mut self, parent: &Header, header: &Header) -> Result<ValidationReport> {
        let extra = self.verify_header_fields(parent, header)?;
        let expected: Vec<_> = self.snapshot.validators.iter().copied().collect();
        let digest = header.commit_digest()?;
        let mut signers = BTreeSet::new();
        for seal in &extra.seals {
            let signer = recover_address(digest, seal)?;
            if !self.snapshot.validators.contains(&signer) {
                return Err(invalid("commit signer is not an active validator"));
            }
            if !signers.insert(signer) {
                return Err(invalid("duplicate commit signer"));
            }
        }
        let required = (2 * expected.len()).div_ceil(3);
        if signers.len() < required {
            return Err(invalid(format!(
                "insufficient commit seals: {} < {required}",
                signers.len()
            )));
        }
        if let Some(activation) = self
            .spec
            .hybrid
            .as_ref()
            .and_then(|p| p.consensus_activation_height)
        {
            let registry = self
                .registry
                .as_ref()
                .ok_or_else(|| invalid("consensus registry missing"))?;
            let parent_root = if parent.number == 0 {
                crate::auth::KeyRegistry::from_genesis(
                    registry.identity().clone(),
                    self.spec
                        .hybrid
                        .as_ref()
                        .ok_or_else(|| invalid("profile missing"))?
                        .genesis_keys
                        .clone(),
                )?
                .digest()?
            } else {
                crate::auth::BlockAuthentication::decode(
                    ExtraData::decode(&parent.extra_data)?
                        .hybrid
                        .as_deref()
                        .ok_or_else(|| invalid("parent registry root missing"))?,
                )?
                .registry_root
            };
            if registry.digest()? != parent_root {
                return Err(invalid("consensus registry is not anchored to parent"));
            }
            crate::auth::verify_commit_certificate(header, &extra, registry, activation)?;
        }
        let report = ValidationReport {
            number: header.number,
            hash: header.hash()?,
            validator_count: expected.len(),
            required_commits: required,
            commit_signers: signers.into_iter().collect(),
            scope: "qbft_header_and_certificate",
        };
        self.snapshot.apply(header, &extra, self.spec.epoch_length);
        Ok(report)
    }
    /// Header/body validation for an uncommitted proposal; never changes the validator snapshot.
    pub fn verify_proposal(&self, parent: &Header, block: &Block) -> Result<()> {
        let extra = self.verify_header_fields(parent, &block.header)?;
        if !extra.seals.is_empty()
            || extra
                .consensus_seals
                .as_ref()
                .is_some_and(|v| !v.is_empty())
        {
            return Err(invalid("uncommitted proposal contains commit seals"));
        }
        if self
            .spec
            .hybrid
            .as_ref()
            .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            let registry = crate::auth::verify_registry_block(
                &self.spec,
                self.registry
                    .as_ref()
                    .ok_or_else(|| invalid("consensus registry missing"))?,
                block,
            )?;
            let mut snapshot = self.snapshot.clone();
            snapshot.apply(&block.header, &extra, self.spec.epoch_length);
            for validator in &snapshot.validators {
                registry.key_at(
                    *validator,
                    block
                        .header
                        .number
                        .checked_add(1)
                        .ok_or_else(|| invalid("height overflow"))?,
                )?;
            }
        }
        block.verify_body()
    }
    fn verify_header_fields(&self, parent: &Header, header: &Header) -> Result<ExtraData> {
        self.authentication.ensure_supported(header.number)?;
        if parent.number.checked_add(1) != Some(header.number)
            || header.parent_hash != parent.hash()?
        {
            return Err(invalid("block number or parent hash discontinuity"));
        }
        if header.timestamp
            < parent
                .timestamp
                .checked_add(self.spec.block_period)
                .ok_or_else(|| invalid("timestamp overflow"))?
        {
            return Err(invalid(
                "block timestamp is before minimum ShieldBFT period",
            ));
        }
        if header.difficulty != U256::from(1) || header.mix_hash != BFT_MIX {
            return Err(invalid("invalid ShieldBFT difficulty or mixHash"));
        }
        if header.gas_limit < 5000
            || header.gas_limit > i64::MAX as u64
            || header.gas_used > header.gas_limit
            || header.gas_limit.abs_diff(parent.gas_limit) >= parent.gas_limit / 1024
        {
            return Err(invalid("invalid gas limit, gas used or gas limit delta"));
        }
        let extra = ExtraData::decode(&header.extra_data)?;
        let expected: Vec<_> = self.snapshot.validators.iter().copied().collect();
        match (&self.spec.hybrid, &extra.hybrid) {
            (None, None) => {}
            (Some(_), Some(bytes)) => {
                crate::auth::BlockAuthentication::decode(bytes)?;
            }
            _ => {
                return Err(invalid(
                    "block authentication extension does not match genesis profile",
                ))
            }
        }
        if extra.consensus_seals.is_some()
            != self
                .spec
                .hybrid
                .as_ref()
                .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            return Err(invalid(
                "consensus certificate extension does not match profile",
            ));
        }
        if extra.vanity.len() != 32 || header.nonce != [0; 8] {
            return Err(invalid(
                "ShieldBFT requires 32-byte vanity and zero header nonce",
            ));
        }
        if expected.is_empty() || extra.validators != expected {
            return Err(invalid(
                "header validators do not match parent-derived sorted validator set",
            ));
        }
        if !self.snapshot.validators.contains(&header.beneficiary) {
            return Err(invalid("block proposer is not an active validator"));
        }
        Ok(extra)
    }
}
impl ConsensusVerifier for QbftVerifier {
    fn engine_id(&self) -> &'static str {
        if self
            .spec
            .hybrid
            .as_ref()
            .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            "qtsos-shieldbft-hybrid-consensus-v1"
        } else if self.spec.hybrid.is_some() {
            "qtsos-shieldbft-hybrid-transactions-v1"
        } else {
            "besu-26.2-qbft-london-v1"
        }
    }
    fn verify_next(&mut self, parent: &Header, block: &Block) -> Result<ValidationReport> {
        block.verify_body()?;
        let registry = self
            .registry
            .as_ref()
            .map(|r| crate::auth::verify_registry_block(&self.spec, r, block))
            .transpose()?;
        let mut next = self.clone();
        let mut report = next.verify_header(parent, &block.header)?;
        if self
            .spec
            .hybrid
            .as_ref()
            .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            if next.snapshot.validators.len() > 128 {
                return Err(invalid("hybrid consensus validator limit exceeded"));
            }
            for validator in &next.snapshot.validators {
                registry
                    .as_ref()
                    .ok_or_else(|| invalid("missing consensus registry"))?
                    .key_at(
                        *validator,
                        block
                            .header
                            .number
                            .checked_add(1)
                            .ok_or_else(|| invalid("height overflow"))?,
                    )?;
            }
        }
        next.registry = registry;
        *self = next;
        report.scope = "qbft_header_certificate_and_transaction_root;execution_not_verified";
        Ok(report)
    }
}

pub fn select_engine(id: &str, spec: ChainSpec) -> Result<Box<dyn ConsensusVerifier>> {
    match id {
        "shieldbft" | "qbft" => Ok(Box::new(QbftVerifier::new(spec)?)),
        _ => Err(Error::Unsupported(format!(
            "consensus engine {id} is not implemented"
        ))),
    }
}
