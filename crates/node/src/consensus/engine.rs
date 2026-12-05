use super::{
    codec::{self, MessageData, Signed, COMMIT, PREPARE, PROPOSAL, ROUND_CHANGE},
    journal::{Journal, Prepared},
};
use crate::{error, pool::TransactionPool, wallet, Result};
use qtsos_chain::{replace_round, Chain};
use qtsos_protocol::{
    shieldbft::{ExtraData, Vote},
    Address, Block, Header, B256,
};
use secp256k1::SecretKey;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    time::{Duration, Instant},
};

pub(crate) enum Action {
    Send { code: u8, raw: Vec<u8> },
    Finalize(Box<Block>),
}
#[derive(Default)]
struct RoundState {
    proposal: Option<Block>,
    prepares: BTreeMap<Address, Signed>,
    commits: BTreeMap<Address, Signed>,
}
pub(crate) struct Engine {
    limits: crate::resources::ResourceLimits,
    key: Option<SecretKey>,
    journal: Journal,
    rounds: BTreeMap<u32, RoundState>,
    changes: BTreeMap<u32, BTreeMap<Address, MessageData>>,
    round_started: Instant,
    last_rebroadcast: Instant,
    awaiting_commit: bool,
    restore: bool,
    deferred: VecDeque<(u8, Vec<u8>)>,
    pub vote_rpc: bool,
    pub committed: u64,
    pub proposed: u64,
    pub prepares_sent: u64,
    pub commits_sent: u64,
    pub round_changes_sent: u64,
}
pub fn proposer(parent: &Header, validators: &[Address], round: u32) -> Result<Address> {
    if validators.is_empty() {
        return Err(error("empty validator set"));
    }
    let first = match validators.binary_search(&parent.beneficiary) {
        Ok(i) => (i + 1) % validators.len(),
        Err(i) => i % validators.len(),
    };
    Ok(validators[(first + round as usize % validators.len()) % validators.len()])
}
fn signed_prepares(values: &[String], chain: &Chain) -> Result<Vec<Signed>> {
    values
        .iter()
        .map(|raw| Ok(decode(chain, PREPARE, &hex::decode(raw)?)?.signed))
        .collect()
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
impl Engine {
    fn retained_bytes(&self) -> usize {
        let rounds = self
            .rounds
            .values()
            .map(|r| {
                r.proposal.as_ref().map(|b| 2 * b.raw.len()).unwrap_or(0)
                    + r.prepares
                        .values()
                        .chain(r.commits.values())
                        .map(|v| v.raw.len())
                        .sum::<usize>()
            })
            .sum::<usize>();
        let changes = self
            .changes
            .values()
            .flat_map(|v| v.values())
            .map(|m| {
                m.signed.raw.len()
                    + m.block.as_ref().map(|b| 2 * b.raw.len()).unwrap_or(0)
                    + m.prepares
                        .iter()
                        .chain(&m.changes)
                        .map(|v| v.raw.len())
                        .sum::<usize>()
            })
            .sum::<usize>();
        rounds + changes + self.deferred.iter().map(|(_, v)| v.len()).sum::<usize>()
    }
    pub fn current_message(&self, code: u8, raw: &[u8]) -> Result<bool> {
        Ok(codec::peek_height(code, raw)? == self.journal.state.height)
    }
    pub fn open(root: &Path, chain: &Chain, key: SecretKey, vote_rpc: bool) -> Result<Self> {
        if chain.pending_validators().len() > 128 {
            return Err(error("active ShieldBFT supports at most 128 validators"));
        }
        if chain
            .spec()
            .hybrid
            .as_ref()
            .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            return Err(error(
                "hybrid consensus requires the independent signer; local-key fallback is forbidden",
            ));
        }
        let journal = Journal::open(root, chain, wallet::address(&key))?;
        Self::from_journal(chain, journal, Some(key), vote_rpc)
    }
    pub fn open_remote(
        chain: &Chain,
        client: crate::signer::Client,
        vote_rpc: bool,
    ) -> Result<Self> {
        if chain.pending_validators().len() > 128 {
            return Err(error("active ShieldBFT supports at most 128 validators"));
        }
        Self::from_journal(chain, Journal::remote(chain, client)?, None, vote_rpc)
    }
    fn from_journal(
        chain: &Chain,
        journal: Journal,
        key: Option<SecretKey>,
        vote_rpc: bool,
    ) -> Result<Self> {
        let engine = Self {
            limits: crate::resources::ResourceLimits::default(),
            key,
            journal,
            rounds: BTreeMap::new(),
            changes: BTreeMap::new(),
            round_started: Instant::now(),
            last_rebroadcast: Instant::now(),
            awaiting_commit: false,
            restore: true,
            deferred: VecDeque::new(),
            vote_rpc,
            committed: 0,
            proposed: 0,
            prepares_sent: 0,
            commits_sent: 0,
            round_changes_sent: 0,
        };
        if let Some(pc) = &engine.journal.state.prepared {
            let block = Block::decode(&hex::decode(&pc.block)?)?;
            engine.check_prepared(
                chain,
                pc.round,
                pc.hash,
                &block,
                &signed_prepares(&pc.prepares, chain)?,
            )?;
        }
        Ok(engine)
    }
    pub fn active(&self, chain: &Chain) -> bool {
        chain.pending_validators().contains(&self.journal.address())
    }
    pub fn set_limits(&mut self, limits: crate::resources::ResourceLimits) -> Result<()> {
        limits.validate()?;
        if self
            .journal
            .state
            .records
            .values()
            .any(|r| r.message.len() / 2 > limits.p2p_message_bytes)
        {
            return Err(error(
                "restored signing record exceeds configured P2P resource budget",
            ));
        }
        self.limits = limits;
        Ok(())
    }
    pub fn status(&self, chain: &Chain) -> Value {
        json!({"configured":true,"active":self.active(chain),"address":self.journal.address(),
        "independentSigner":self.journal.is_remote(),"hybridConsensus":chain.spec().hybrid.as_ref().is_some_and(|p|p.consensus_activation_height.is_some()),"signerEpoch":self.journal.remote_epoch(),
        "height":self.journal.state.height,"round":self.journal.state.round,"preparedRound":self.journal.state.prepared.as_ref().map(|pc|pc.round),
        "voteRpcEnabled":self.vote_rpc,"signingJournal":if self.journal.is_remote(){"independent_signer_anchored_wal"}else{"sync_wal"},"proposedBlocks":self.proposed,"committedBlocks":self.committed,
        "prepareMessagesSent":self.prepares_sent,"commitMessagesSent":self.commits_sent,"roundChangesSent":self.round_changes_sent})
    }
    pub fn check_signer(&self, chain: &Chain) -> Result<()> {
        chain.ensure_signing_state_healthy()?;
        self.journal.ensure_healthy()
    }
    pub fn propose_vote(&mut self, chain: &Chain, address: Address, add: bool) -> Result<()> {
        self.require_vote_rpc(chain)?;
        if add
            && chain
                .spec()
                .hybrid
                .as_ref()
                .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            chain
                .hybrid_registry()
                .ok_or_else(|| error("consensus registry missing"))?
                .key_at(
                    address,
                    chain
                        .head()
                        .number
                        .checked_add(2)
                        .ok_or_else(|| error("height overflow"))?,
                )?;
        }

        if address == Address::ZERO {
            return Err(error("zero validator address rejected"));
        }
        if !add
            && chain.pending_validators().len() == 1
            && chain.pending_validators().contains(&address)
        {
            return Err(error("cannot remove the final validator"));
        }
        self.journal.propose_vote(address, add)
    }
    pub fn discard_vote(&mut self, chain: &Chain, address: Address) -> Result<()> {
        self.require_vote_rpc(chain)?;
        self.journal.discard_vote(address)
    }
    pub fn pending_votes(&self, chain: &Chain) -> Result<Value> {
        self.require_vote_rpc(chain)?;
        Ok(json!(self.journal.state.votes))
    }
    fn require_vote_rpc(&self, chain: &Chain) -> Result<()> {
        if !self.vote_rpc || !self.active(chain) {
            return Err(error("local ShieldBFT vote RPC requires an active validator and explicit loopback-only enablement"));
        }
        Ok(())
    }
    fn synchronize(&mut self, chain: &Chain) -> Result<()> {
        chain.ensure_signing_state_healthy()?;
        self.journal.ensure_healthy()?;
        if self.journal.sync_chain(chain)? {
            self.rounds.clear();
            self.changes.clear();
            self.round_started = Instant::now();
            self.awaiting_commit = false;
            self.restore = false;
        }
        Ok(())
    }
    fn quorum(&self, chain: &Chain) -> usize {
        (2 * chain.pending_validators().len()).div_ceil(3)
    }
    fn check_prepares(
        &self,
        chain: &Chain,
        round: u32,
        hash: B256,
        prepares: &[Signed],
    ) -> Result<()> {
        if prepares.len() < self.quorum(chain) {
            return Err(error("prepared certificate has insufficient prepares"));
        }
        let mut authors = std::collections::BTreeSet::new();
        for p in prepares {
            if p.code != PREPARE
                || p.height != self.journal.state.height
                || p.round != round
                || p.digest != Some(hash)
                || !authors.insert(p.author)
            {
                return Err(error(
                    "prepared certificate has inconsistent/duplicate prepare",
                ));
            }
        }
        Ok(())
    }
    fn check_prepared(
        &self,
        chain: &Chain,
        round: u32,
        hash: B256,
        block: &Block,
        prepares: &[Signed],
    ) -> Result<()> {
        if block.header.number != self.journal.state.height
            || ExtraData::decode(&block.header.extra_data)?.round != u64::from(round)
            || block.header.commit_digest()? != hash
        {
            return Err(error("prepared block hash/height/round mismatch"));
        }
        self.check_prepares(chain, round, hash, prepares)?;
        chain.validate_proposal(block)?;
        Ok(())
    }
    fn check_change(&self, chain: &Chain, message: &MessageData) -> Result<()> {
        match (message.signed.prepared, message.block.as_ref()) {
            (Some((round, hash)), Some(block)) => {
                self.check_prepared(chain, round, hash, block, &message.prepares)
            }
            (None, None) if message.prepares.is_empty() => Ok(()),
            _ => Err(error(
                "round-change block/proof does not match prepared metadata",
            )),
        }
    }
    fn check_proposal(&self, chain: &Chain, message: &MessageData, now: u64) -> Result<()> {
        let signed = &message.signed;
        let block = message
            .block
            .as_ref()
            .ok_or_else(|| error("proposal block missing"))?;
        let validators = chain.pending_validators();
        if signed.author != proposer(chain.head(), &validators, signed.round)?
            || block.header.number != signed.height
            || ExtraData::decode(&block.header.extra_data)?.round != u64::from(signed.round)
            || block.header.timestamp > now.saturating_add(2)
        {
            return Err(error("proposal author/height/round/timestamp invalid"));
        }
        if signed.round == 0 {
            if !message.changes.is_empty()
                || !message.prepares.is_empty()
                || block.header.beneficiary != signed.author
            {
                return Err(error(
                    "round-zero proposal has invalid justification/proposer",
                ));
            }
        } else {
            if message.changes.len() < self.quorum(chain) {
                return Err(error("future proposal lacks round-change quorum"));
            }
            let mut metadata = BTreeMap::new();
            for rc in &message.changes {
                if rc.height != signed.height || rc.round != signed.round {
                    return Err(error(
                        "proposal round-change certificate height/round mismatch",
                    ));
                }
                if let Some((round, hash)) = rc.prepared {
                    if metadata.insert(round, hash).is_some_and(|old| old != hash) {
                        return Err(error(
                            "conflicting prepared metadata in round-change certificate",
                        ));
                    }
                }
            }
            if let Some((old_round, hash)) = metadata.last_key_value() {
                self.check_prepares(chain, *old_round, *hash, &message.prepares)?;
                if replace_round(block, u64::from(*old_round), Vec::new())?
                    .header
                    .commit_digest()?
                    != *hash
                {
                    return Err(error("proposal does not preserve highest prepared value"));
                }
            } else if !message.prepares.is_empty() || block.header.beneficiary != signed.author {
                return Err(error(
                    "unprepared future proposal has invalid prepares/proposer",
                ));
            }
        }
        chain.validate_proposal(block)?;
        Ok(())
    }
    pub fn receive(
        &mut self,
        chain: &Chain,
        code: u8,
        raw: &[u8],
        now: u64,
    ) -> Result<Vec<Action>> {
        self.synchronize(chain)?;
        if raw.len() > self.limits.p2p_message_bytes
            || self
                .retained_bytes()
                .saturating_add(raw.len().saturating_mul(4))
                > self.limits.consensus_retained_bytes
        {
            return Err(error("ShieldBFT retained-message resource budget exceeded"));
        }
        let height = codec::peek_height(code, raw)?;
        if height != self.journal.state.height {
            if height == self.journal.state.height.saturating_add(1)
                && self.deferred.len() < 128
                && self
                    .deferred
                    .iter()
                    .map(|(_, raw)| raw.len())
                    .sum::<usize>()
                    + raw.len()
                    <= self.limits.consensus_retained_bytes / 2
            {
                self.deferred.push_back((code, raw.to_vec()));
            }
            return Ok(Vec::new());
        }
        let message = decode(chain, code, raw)?;
        if message.signed.height != self.journal.state.height {
            return Ok(Vec::new());
        }
        if message.signed.round > self.journal.state.round.saturating_add(64) {
            return Err(error("ShieldBFT future round window exceeded"));
        }
        let mut actions = Vec::new();
        self.accept(chain, message, now, &mut actions)?;
        self.progress(chain, &mut actions)?;
        Ok(actions)
    }
    fn accept(
        &mut self,
        chain: &Chain,
        message: MessageData,
        now: u64,
        actions: &mut Vec<Action>,
    ) -> Result<()> {
        let incoming_bytes = message.signed.raw.len()
            + message.block.as_ref().map(|b| 2 * b.raw.len()).unwrap_or(0)
            + message
                .prepares
                .iter()
                .chain(&message.changes)
                .map(|p| p.raw.len())
                .sum::<usize>();
        if self.retained_bytes().saturating_add(incoming_bytes)
            > self.limits.consensus_retained_bytes
        {
            return Err(error("ShieldBFT retained-message resource budget exceeded"));
        }
        let signed = &message.signed;
        let round = signed.round;
        let current = self.journal.state.round;
        if round < current {
            return Ok(());
        }
        if signed.code == ROUND_CHANGE {
            self.check_change(chain, &message)?;
            self.changes
                .entry(round)
                .or_default()
                .entry(signed.author)
                .or_insert(message);
            let f_plus_one = (chain.pending_validators().len() - 1) / 3 + 1;
            let mut authors = std::collections::BTreeSet::new();
            let mut target = None;
            for (r, messages) in self.changes.range(current.saturating_add(1)..) {
                for author in messages.keys() {
                    authors.insert(*author);
                }
                target.get_or_insert(*r);
            }
            if authors.len() >= f_plus_one {
                if let Some(target) = target {
                    self.enter_round(chain, target, actions)?;
                }
            }
            Ok(())
        } else if signed.code == PROPOSAL {
            self.check_proposal(chain, &message, now)?;
            if round > current {
                self.journal.advance_round(round)?;
                self.round_started = Instant::now();
            }
            self.journal.approve_proposal(&message)?;
            let state = self.rounds.entry(round).or_default();
            if state.proposal.is_none() {
                let hash = message
                    .block
                    .as_ref()
                    .ok_or_else(|| error("missing proposal"))?
                    .header
                    .commit_digest()?;
                state.prepares.retain(|_, m| m.digest == Some(hash));
                state.commits.retain(|_, m| m.digest == Some(hash));
                state.proposal = message.block;
            }
            Ok(())
        } else {
            // Authenticated future-round votes may precede their justified proposal.
            // Cache them without advancing the round; only RC/proposal certificates advance it.
            let state = self.rounds.entry(round).or_default();
            if state
                .proposal
                .as_ref()
                .is_some_and(|block| block.header.commit_digest().ok() != signed.digest)
            {
                return Err(error("vote digest differs from accepted proposal"));
            }
            if signed.code == PREPARE {
                state
                    .prepares
                    .entry(signed.author)
                    .or_insert(message.signed);
            } else {
                state.commits.entry(signed.author).or_insert(message.signed);
            }
            Ok(())
        }
    }
    fn enter_round(&mut self, chain: &Chain, round: u32, actions: &mut Vec<Action>) -> Result<()> {
        if round <= self.journal.state.round {
            return Ok(());
        }
        self.journal.advance_round(round)?;
        self.round_started = Instant::now();
        self.rounds.retain(|r, _| r.saturating_add(1) >= round);
        self.changes.retain(|r, _| r.saturating_add(1) >= round);
        if !self.active(chain) {
            return Ok(());
        }
        let pc = self.journal.state.prepared.clone();
        let block = pc
            .as_ref()
            .map(|p| -> Result<Block> { Ok(Block::decode(&hex::decode(&p.block)?)?) })
            .transpose()?;
        let prepares = pc
            .as_ref()
            .map(|p| signed_prepares(&p.prepares, chain))
            .transpose()?
            .unwrap_or_default();
        let payload = codec::change_payload(
            self.journal.state.height,
            round,
            pc.as_ref().map(|p| (p.round, p.hash)),
        );
        let raw =
            self.journal
                .sign(self.key.as_ref(), ROUND_CHANGE, round, &payload, |signed| {
                    codec::change(signed, block.as_ref(), &prepares)
                })?;
        let message = decode(chain, ROUND_CHANGE, &raw)?;
        self.changes
            .entry(round)
            .or_default()
            .insert(message.signed.author, message);
        self.round_changes_sent += 1;
        actions.push(Action::Send {
            code: ROUND_CHANGE,
            raw,
        });
        Ok(())
    }
    fn progress(&mut self, chain: &Chain, actions: &mut Vec<Action>) -> Result<()> {
        let round = self.journal.state.round;
        let address = self.journal.address();
        let quorum = self.quorum(chain);
        let Some(block) = self.rounds.get(&round).and_then(|r| r.proposal.clone()) else {
            return Ok(());
        };
        let hash = block.header.commit_digest()?;
        if self.active(chain) && !self.rounds[&round].prepares.contains_key(&address) {
            let payload = codec::prepare_payload(self.journal.state.height, round, hash);
            let raw = self
                .journal
                .sign(self.key.as_ref(), PREPARE, round, &payload, |signed| {
                    signed.to_vec()
                })?;
            let signed = decode(chain, PREPARE, &raw)?.signed;
            self.rounds
                .entry(round)
                .or_default()
                .prepares
                .insert(address, signed);
            self.prepares_sent += 1;
            actions.push(Action::Send { code: PREPARE, raw });
        }
        if self.rounds[&round].prepares.len() >= quorum {
            if self
                .journal
                .state
                .prepared
                .as_ref()
                .is_none_or(|pc| pc.round < round)
            {
                self.journal.state.prepared = Some(Prepared {
                    round,
                    hash,
                    block: hex::encode(&block.raw),
                    prepares: self.rounds[&round]
                        .prepares
                        .values()
                        .map(|p| hex::encode(&p.raw))
                        .collect(),
                });
                self.journal.save()?;
            }
            if self.active(chain) && !self.rounds[&round].commits.contains_key(&address) {
                let payload =
                    codec::unsigned_commit_payload(self.journal.state.height, round, hash);
                let raw =
                    self.journal
                        .sign(self.key.as_ref(), COMMIT, round, &payload, |signed| {
                            signed.to_vec()
                        })?;
                let signed = decode(chain, COMMIT, &raw)?.signed;
                self.rounds
                    .entry(round)
                    .or_default()
                    .commits
                    .insert(address, signed);
                self.commits_sent += 1;
                actions.push(Action::Send { code: COMMIT, raw });
            }
        }
        if !self.awaiting_commit && self.rounds[&round].commits.len() >= quorum {
            let seals = self.rounds[&round]
                .commits
                .values()
                .map(|m| m.seal.clone().ok_or_else(|| error("commit seal missing")))
                .collect::<Result<Vec<_>>>()?;
            self.awaiting_commit = true;
            self.committed += 1;
            let mut finalized = replace_round(&block, u64::from(round), seals)?;
            if chain
                .spec()
                .hybrid
                .as_ref()
                .is_some_and(|p| p.consensus_activation_height.is_some())
            {
                let proofs = self.rounds[&round]
                    .commits
                    .values()
                    .map(|m| m.commit_hybrid.clone())
                    .collect::<Option<Vec<_>>>();
                let activation = chain
                    .spec()
                    .hybrid
                    .as_ref()
                    .and_then(|p| p.consensus_activation_height)
                    .ok_or_else(|| error("consensus profile missing"))?;
                if let Some(proofs) = proofs {
                    finalized = qtsos_chain::with_consensus_seals(&finalized, proofs)?;
                } else if block.header.number >= activation {
                    return Err(error("mandatory hybrid commit seal absent"));
                }
            }
            actions.push(Action::Finalize(Box::new(finalized)));
        }
        Ok(())
    }
    fn transactions(&self, chain: &Chain, pool: &TransactionPool) -> Result<Vec<Vec<u8>>> {
        let fee = chain.head().next_base_fee()?;
        let next_height = chain
            .head()
            .number
            .checked_add(1)
            .ok_or_else(|| error("height overflow"))?;
        let mut groups = BTreeMap::<Address, BTreeMap<u64, _>>::new();
        for entry in pool.transactions() {
            groups
                .entry(entry.transaction.signer)
                .or_default()
                .insert(entry.transaction.nonce, entry);
        }
        let payload_budget = if chain
            .spec()
            .hybrid
            .as_ref()
            .is_some_and(|p| p.consensus_activation_height.is_some())
        {
            self.limits
                .proposal_target_bytes
                .saturating_sub(65536)
                .min(qtsos_protocol::auth::MAX_CONSENSUS_TRANSACTION_BYTES)
        } else {
            self.limits.proposal_target_bytes.saturating_sub(65536)
        };
        let mut remaining = chain.head().gas_limit;
        let mut bytes = 0;
        let mut out = Vec::new();
        let mut registry = chain.hybrid_registry().cloned();
        let mut witness_count = 0;
        let mut registration_count = 0;
        for (address, transactions) in groups {
            let mut nonce = chain.account_info(address)?.map(|a| a.nonce).unwrap_or(0);
            for (number, tx) in transactions {
                if number != nonce
                    || tx.transaction.gas_price < fee
                    || tx.transaction.gas_limit > remaining
                    || bytes + tx.raw.len() > payload_budget
                {
                    break;
                }
                if let Some(current) = &mut registry {
                    if out.len() >= qtsos_protocol::auth::MAX_HYBRID_TRANSACTIONS {
                        return Ok(out);
                    }
                    if tx.hybrid.is_some() {
                        if witness_count >= qtsos_protocol::auth::MAX_BLOCK_WITNESSES {
                            break;
                        }
                        witness_count += 1;
                    }
                    if let Some(binding) =
                        qtsos_protocol::auth::registration_binding(&tx.transaction)?
                    {
                        if registration_count >= qtsos_protocol::auth::MAX_REGISTRATIONS_PER_BLOCK {
                            break;
                        }
                        let mut candidate = current.clone();
                        if candidate.apply(binding, next_height).is_err() {
                            break;
                        }
                        *current = candidate;
                        registration_count += 1;
                    }
                }
                remaining -= tx.transaction.gas_limit;
                bytes += tx.raw.len();
                out.push(tx.raw.clone());
                nonce += 1;
                if out.len() >= 512 {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }
    pub fn tick(&mut self, chain: &Chain, pool: &TransactionPool, now: u64) -> Result<Vec<Action>> {
        self.journal.ensure_healthy()?;
        self.synchronize(chain)?;
        let mut actions = Vec::new();
        let deferred = std::mem::take(&mut self.deferred);
        for (code, raw) in deferred {
            if codec::peek_height(code, &raw).ok() == Some(self.journal.state.height) {
                if let Ok(message) = decode(chain, code, &raw) {
                    if self.accept(chain, message, now, &mut actions).is_ok() {
                        self.progress(chain, &mut actions)?;
                    }
                }
            } else if codec::peek_height(code, &raw).ok()
                == Some(self.journal.state.height.saturating_add(1))
            {
                self.deferred.push_back((code, raw));
            }
        }
        self.journal.ensure_healthy()?;
        if self.restore {
            self.restore = false;
            let records = self
                .journal
                .state
                .records
                .values()
                .filter(|r| r.round == self.journal.state.round)
                .cloned()
                .collect::<Vec<_>>();
            for record in records {
                let raw = hex::decode(&record.message)?;
                let message = decode(chain, record.code, &raw)?;
                self.accept(chain, message, now, &mut actions)?;
                actions.push(Action::Send {
                    code: record.code,
                    raw,
                });
            }
            self.progress(chain, &mut actions)?;
        }
        if !self.active(chain) || self.awaiting_commit {
            return Ok(actions);
        }
        let round = self.journal.state.round;
        let wait = chain
            .head()
            .timestamp
            .saturating_add(chain.spec().block_period)
            .saturating_sub(now);
        let timeout = chain
            .spec()
            .request_timeout
            .saturating_mul(1u64 << round.min(10))
            .min(3600)
            .saturating_add(wait);
        if self.round_started.elapsed() >= Duration::from_secs(timeout) {
            self.enter_round(
                chain,
                round
                    .checked_add(1)
                    .filter(|r| *r <= i32::MAX as u32)
                    .ok_or_else(|| error("ShieldBFT round overflow"))?,
                &mut actions,
            )?;
        }
        let round = self.journal.state.round;
        let validators = chain.pending_validators();
        if proposer(chain.head(), &validators, round)? == self.journal.address()
            && now
                >= chain
                    .head()
                    .timestamp
                    .saturating_add(chain.spec().block_period)
            && self
                .rounds
                .get(&round)
                .is_none_or(|state| state.proposal.is_none())
        {
            let changes = self
                .changes
                .get(&round)
                .map(|m| m.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            if round == 0 || changes.len() >= self.quorum(chain) {
                let best = changes
                    .iter()
                    .filter_map(|m| m.signed.prepared.map(|(r, _)| (r, m)))
                    .max_by_key(|(r, _)| *r)
                    .map(|(_, m)| m);
                let (block, prepares) = if let Some(prepared) = best {
                    (
                        replace_round(
                            prepared
                                .block
                                .as_ref()
                                .ok_or_else(|| error("prepared block missing"))?,
                            u64::from(round),
                            Vec::new(),
                        )?,
                        prepared.prepares.clone(),
                    )
                } else {
                    let vote = if self
                        .journal
                        .state
                        .height
                        .is_multiple_of(chain.spec().epoch_length)
                    {
                        None
                    } else {
                        self.journal
                            .state
                            .votes
                            .iter()
                            .find(|(address, add)| {
                                chain.vote_needed(**address, **add, self.journal.address())
                            })
                            .map(|(recipient, add)| Vote {
                                recipient: *recipient,
                                add: *add,
                            })
                    };
                    let transactions = self.transactions(chain, pool)?;
                    let witnesses = transactions
                        .iter()
                        .filter_map(|raw| {
                            pool.get(qtsos_protocol::keccak256(raw))
                                .and_then(|e| e.hybrid.clone())
                        })
                        .collect();
                    (
                        chain.build_proposal_authenticated(
                            self.journal.address(),
                            u64::from(round),
                            now,
                            vote,
                            transactions,
                            witnesses,
                        )?,
                        Vec::new(),
                    )
                };
                let signed_changes = changes.iter().map(|m| m.signed.clone()).collect::<Vec<_>>();
                let payload = codec::proposal_payload(self.journal.state.height, round, &block);
                let estimate = qtsos_protocol::safe_rlp::list(&[
                    payload.clone(),
                    qtsos_protocol::safe_rlp::bytes(&[0; 65]),
                ]);
                let envelope = codec::proposal(&estimate, &signed_changes, &prepares);
                let auth_overhead = if chain
                    .spec()
                    .hybrid
                    .as_ref()
                    .is_some_and(|p| p.consensus_activation_height.is_some())
                {
                    codec::signature_preimage(PROPOSAL, &payload).len() + 4096
                } else {
                    0
                };
                if envelope.len().saturating_add(auth_overhead) > self.limits.p2p_message_bytes
                    || snap::raw::Encoder::new().compress_vec(&envelope)?.len() + 1
                        > crate::resources::RLPX_FRAME_MAX - 256
                {
                    return Err(error(
                        "refusing to sign a proposal beyond the configured P2P envelope",
                    ));
                }
                let raw =
                    self.journal
                        .sign(self.key.as_ref(), PROPOSAL, round, &payload, |signed| {
                            codec::proposal(signed, &signed_changes, &prepares)
                        })?;
                let message = decode(chain, PROPOSAL, &raw)?;
                self.accept(chain, message, now, &mut actions)?;
                self.proposed += 1;
                actions.push(Action::Send {
                    code: PROPOSAL,
                    raw,
                });
                self.progress(chain, &mut actions)?;
            }
        }
        if self.last_rebroadcast.elapsed() >= Duration::from_secs(1) {
            self.last_rebroadcast = Instant::now();
            for record in self
                .journal
                .state
                .records
                .values()
                .filter(|r| r.round == self.journal.state.round)
            {
                actions.push(Action::Send {
                    code: record.code,
                    raw: hex::decode(&record.message)?,
                });
            }
        }
        Ok(actions)
    }
}

fn decode(chain: &Chain, code: u8, raw: &[u8]) -> Result<MessageData> {
    codec::decode_for(
        chain.spec(),
        chain.hybrid_registry(),
        code,
        raw,
        &chain.pending_validators(),
    )
}
