//! Bounded London transaction pool. Admission is distinct from successful EVM execution.
mod journal;
use crate::{error, Result};
use qtsos_chain::Chain;
use qtsos_protocol::{transaction::SignedTransaction, Address, B256, U256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub struct PoolConfig {
    pub max_transactions: usize,
    pub max_bytes: usize,
    pub max_transaction_bytes: usize,
    pub max_per_account: usize,
    pub max_nonce_gap: u64,
    pub lifetime: Duration,
}
impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_transactions: 4096,
            max_bytes: 64 * 1024 * 1024,
            max_transaction_bytes: 8 * 1024 * 1024,
            max_per_account: 64,
            max_nonce_gap: 64,
            lifetime: Duration::from_secs(3600),
        }
    }
}
#[derive(Clone, Debug)]
pub struct PoolTransaction {
    pub hybrid: Option<qtsos_protocol::auth::HybridEnvelope>,
    extra_bytes: usize,
    admitted_ms: u64,
    pub raw: Vec<u8>,
    pub transaction: SignedTransaction,
    inserted: Instant,
}
pub struct TransactionPool {
    config: PoolConfig,
    entries: BTreeMap<B256, PoolTransaction>,
    by_sender: BTreeMap<Address, BTreeMap<u64, B256>>,
    bytes: usize,
    journal: Option<journal::Journal>,
}
#[derive(serde::Serialize, Debug, PartialEq, Eq)]
pub struct PoolStatus {
    pub pending: usize,
    pub queued: usize,
    pub bytes: usize,
}

fn cost(tx: &SignedTransaction) -> Result<U256> {
    tx.gas_price
        .checked_mul(U256::from(tx.gas_limit))
        .and_then(|gas| gas.checked_add(tx.value))
        .ok_or_else(|| error("transaction maximum cost overflow"))
}
fn increased(old: U256, new: U256) -> bool {
    let bump = old / U256::from(10) + U256::from(u8::from(old % U256::from(10) != U256::ZERO));
    old.checked_add(bump.max(U256::from(1)))
        .is_some_and(|threshold| new >= threshold)
}
impl TransactionPool {
    pub fn new(config: PoolConfig) -> Result<Self> {
        if config.max_transactions == 0
            || config.max_transactions > journal::MAX_TRANSACTIONS
            || config.max_bytes == 0
            || config.max_bytes > journal::MAX_BYTES
            || config.max_transaction_bytes == 0
            || config.max_transaction_bytes > journal::MAX_TRANSACTION_BYTES
            || config.max_per_account == 0
            || config.lifetime.is_zero()
        {
            return Err(error("invalid transaction pool limits"));
        }
        Ok(Self {
            config,
            entries: BTreeMap::new(),
            by_sender: BTreeMap::new(),
            bytes: 0,
            journal: None,
        })
    }
    /// Recover only transactions valid against the current committed chain.
    /// Expiry remains anchored to the original admission time across restarts.
    pub fn open(config: PoolConfig, path: impl AsRef<Path>, chain: &Chain) -> Result<Self> {
        let mut pool = Self::new(config)?;
        let mut journal = journal::Journal::open(path.as_ref(), chain)?;
        let mut stored = journal.load()?;
        let mut order = BTreeMap::new();
        for entry in stored.drain(..) {
            let tx = SignedTransaction::decode(&entry.raw, chain.chain_id())?;
            if order.insert((tx.signer, tx.nonce), entry).is_some() {
                return Err(error("pool journal has conflicting sender/nonce records"));
            }
        }
        let now = timestamp_ms()?;
        let mut discarded = Vec::new();
        for ((sender, _), entry) in order {
            // Surface state I/O/corruption rather than treating it as an invalid transaction.
            chain.account_info(sender)?;
            let age = Duration::from_millis(now.saturating_sub(entry.timestamp_ms));
            if entry.timestamp_ms > now || age >= pool.config.lifetime {
                discarded.push(entry.hash);
                continue;
            }
            let inserted = Instant::now()
                .checked_sub(age)
                .ok_or_else(|| error("pool recovery clock overflow"))?;
            if pool
                .insert_at(entry.raw, chain, entry.timestamp_ms, inserted, entry.hybrid)
                .is_err()
            {
                discarded.push(entry.hash);
            }
        }
        journal.update(&discarded, None)?;
        pool.journal = Some(journal);
        Ok(pool)
    }
    fn ensure_healthy(&self) -> Result<()> {
        if let Some(journal) = &self.journal {
            journal.ensure_healthy()?;
        }
        Ok(())
    }
    pub fn contains(&self, hash: B256) -> bool {
        self.entries.contains_key(&hash)
    }
    pub fn get(&self, hash: B256) -> Option<&PoolTransaction> {
        self.entries.get(&hash)
    }
    pub fn transactions(&self) -> impl Iterator<Item = &PoolTransaction> {
        self.entries.values()
    }
    pub fn insert(&mut self, raw: Vec<u8>, chain: &Chain) -> Result<(B256, bool)> {
        self.insert_at(raw, chain, timestamp_ms()?, Instant::now(), None)
    }
    pub fn insert_hybrid(
        &mut self,
        envelope: qtsos_protocol::auth::HybridEnvelope,
        chain: &Chain,
    ) -> Result<(B256, bool)> {
        self.insert_at(
            envelope.payload.clone(),
            chain,
            timestamp_ms()?,
            Instant::now(),
            Some(envelope),
        )
    }
    fn insert_at(
        &mut self,
        raw: Vec<u8>,
        chain: &Chain,
        timestamp: u64,
        inserted: Instant,
        hybrid: Option<qtsos_protocol::auth::HybridEnvelope>,
    ) -> Result<(B256, bool)> {
        self.ensure_healthy()?;
        if raw.len() > self.config.max_transaction_bytes {
            return Err(error("transaction exceeds pool byte limit"));
        }
        let transaction = SignedTransaction::decode(&raw, chain.chain_id())?;
        if transaction.gas_price == U256::ZERO {
            return Err(error("zero fee cap rejected by local pool policy"));
        }
        let hash = transaction.hash;
        chain.validate_pool_transaction(&transaction)?;
        chain.validate_pool_auth(&raw, hybrid.as_ref())?;
        let encoded = hybrid.as_ref().map(|e| e.encode()).transpose()?;
        let extra_bytes = encoded.as_ref().map(Vec::len).unwrap_or(0);
        if let Some(previous) = self.entries.get(&hash) {
            if hybrid.is_some()
                && previous.hybrid.as_ref().map(|e| e.encode()).transpose()? != encoded
            {
                let next = self.bytes - previous.extra_bytes + extra_bytes;
                if next > self.config.max_bytes {
                    return Err(error("pool witness refresh exceeds byte limit"));
                }
                if let Some(j) = &mut self.journal {
                    j.update(
                        &[],
                        Some((hash, previous.admitted_ms, &raw, hybrid.as_ref())),
                    )?;
                }
                if let Some(e) = self.entries.get_mut(&hash) {
                    e.hybrid = hybrid;
                    e.extra_bytes = extra_bytes;
                }
                self.bytes = next;
            }
            return Ok((hash, false));
        }
        let state_nonce = chain
            .account_info(transaction.signer)?
            .map(|account| account.nonce)
            .unwrap_or(0);
        if transaction.nonce - state_nonce > self.config.max_nonce_gap {
            return Err(error("transaction nonce gap exceeds pool limit"));
        }
        let account = self.by_sender.get(&transaction.signer);
        let replacement = account
            .and_then(|items| items.get(&transaction.nonce))
            .copied();
        if let Some(previous) = replacement.and_then(|id| self.entries.get(&id)) {
            let old = &previous.transaction;
            if !increased(old.gas_price, transaction.gas_price)
                || !increased(
                    old.priority_fee.unwrap_or(old.gas_price),
                    transaction.priority_fee.unwrap_or(transaction.gas_price),
                )
            {
                return Err(error("replacement transaction underpriced: both fee caps require at least a 10% bump"));
            }
        } else if account.map(|items| items.len()).unwrap_or(0) >= self.config.max_per_account {
            return Err(error("per-account transaction pool limit reached"));
        }
        let old_bytes = replacement
            .and_then(|id| self.entries.get(&id))
            .map(|entry| entry.raw.len() + entry.extra_bytes)
            .unwrap_or(0);
        let next_bytes = self
            .bytes
            .checked_sub(old_bytes)
            .and_then(|size| size.checked_add(raw.len() + extra_bytes))
            .ok_or_else(|| error("pool byte accounting overflow"))?;
        if next_bytes > self.config.max_bytes
            || (replacement.is_none() && self.entries.len() >= self.config.max_transactions)
        {
            return Err(error("transaction pool is full"));
        }
        let mut reserved = cost(&transaction)?;
        if let Some(account) = account {
            for id in account.values().filter(|id| Some(**id) != replacement) {
                if let Some(entry) = self.entries.get(id) {
                    reserved = reserved
                        .checked_add(cost(&entry.transaction)?)
                        .ok_or_else(|| error("reserved balance overflow"))?;
                }
            }
        }
        let balance = chain
            .account_info(transaction.signer)?
            .map(|account| account.balance)
            .unwrap_or_default();
        if reserved > balance {
            return Err(error(
                "insufficient balance for all reserved pool transactions",
            ));
        }
        if let Some(journal) = &mut self.journal {
            journal.update(
                &replacement.into_iter().collect::<Vec<_>>(),
                Some((hash, timestamp, &raw, hybrid.as_ref())),
            )?;
        }
        if let Some(old) = replacement {
            self.remove_memory(old);
        }
        self.bytes = next_bytes;
        self.by_sender
            .entry(transaction.signer)
            .or_default()
            .insert(transaction.nonce, hash);
        self.entries.insert(
            hash,
            PoolTransaction {
                hybrid,
                extra_bytes,
                admitted_ms: timestamp,
                raw,
                transaction,
                inserted,
            },
        );
        Ok((hash, true))
    }
    fn remove_memory(&mut self, hash: B256) {
        if let Some(entry) = self.entries.remove(&hash) {
            self.bytes -= entry.raw.len() + entry.extra_bytes;
            if let Some(account) = self.by_sender.get_mut(&entry.transaction.signer) {
                account.remove(&entry.transaction.nonce);
                if account.is_empty() {
                    self.by_sender.remove(&entry.transaction.signer);
                }
            }
        }
    }
    pub fn revalidate(&mut self, chain: &Chain) -> Result<()> {
        self.ensure_healthy()?;
        let mut remove = BTreeSet::new();
        for (sender, account) in &self.by_sender {
            let balance = chain
                .account_info(*sender)?
                .map(|a| a.balance)
                .unwrap_or_default();
            let mut reserved = U256::ZERO;
            for hash in account.values() {
                if let Some(entry) = self.entries.get(hash) {
                    if entry.inserted.elapsed() > self.config.lifetime
                        || chain.validate_pool_transaction(&entry.transaction).is_err()
                        || chain
                            .validate_pool_auth(&entry.raw, entry.hybrid.as_ref())
                            .is_err()
                    {
                        remove.insert(*hash);
                        continue;
                    }
                    match cost(&entry.transaction)
                        .ok()
                        .and_then(|value| reserved.checked_add(value))
                    {
                        Some(total) if total <= balance => reserved = total,
                        _ => {
                            remove.insert(*hash);
                        }
                    }
                }
            }
        }
        if let Some(journal) = &mut self.journal {
            journal.update(&remove.iter().copied().collect::<Vec<_>>(), None)?;
        }
        for hash in remove {
            self.remove_memory(hash);
        }
        Ok(())
    }
    pub fn pending_nonce(&self, chain: &Chain, sender: Address) -> Result<u64> {
        let mut nonce = chain.account_info(sender)?.map(|a| a.nonce).unwrap_or(0);
        if let Some(entries) = self.by_sender.get(&sender) {
            while entries
                .get(&nonce)
                .and_then(|hash| self.entries.get(hash))
                .is_some_and(|entry| entry.transaction.gas_price >= chain.head().base_fee)
            {
                if let Some(next) = nonce.checked_add(1) {
                    nonce = next;
                } else {
                    break;
                }
            }
        }
        Ok(nonce)
    }
    pub fn status(&self, chain: &Chain) -> Result<PoolStatus> {
        self.ensure_healthy()?;
        let mut pending = 0;
        for (sender, account) in &self.by_sender {
            let start = chain.account_info(*sender)?.map(|a| a.nonce).unwrap_or(0);
            pending += account
                .range(start..self.pending_nonce(chain, *sender)?)
                .count();
        }
        Ok(PoolStatus {
            pending,
            queued: self.entries.len() - pending,
            bytes: self.bytes,
        })
    }
}
fn timestamp_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()
        .map_err(|_| error("pool timestamp overflow"))
}
