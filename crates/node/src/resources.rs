//! Node policy budgets. These do not change chain validity or the original gas/code rules.
use crate::{error, Result};
use clap::Args;
use qtsos_protocol::B256;
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

pub const RLPX_FRAME_MAX: usize = 0x00ff_ffff;
pub const P2P_PAYLOAD_MAX: usize = RLPX_FRAME_MAX - 65536;
pub const RPC_REQUEST_MAX: usize = 2 * 8 * 1024 * 1024 + 65536;
pub const SIGNING_STATE_MAX: usize = 256 * 1024 * 1024;

#[derive(Args, Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLimits {
    #[arg(long,default_value_t=8*1024*1024)]
    pub max_transaction_bytes: usize,
    #[arg(long,default_value_t=64*1024*1024)]
    pub pool_bytes: usize,
    /// Local proposal target; received valid blocks are bounded by P2P message admission.
    #[arg(long,default_value_t=9*1024*1024)]
    pub proposal_target_bytes: usize,
    #[arg(long,default_value_t=P2P_PAYLOAD_MAX)]
    pub p2p_message_bytes: usize,
    #[arg(long,default_value_t=64*1024*1024)]
    pub gossip_cache_bytes: usize,
    #[arg(long,default_value_t=256*1024*1024)]
    pub consensus_retained_bytes: usize,
    #[arg(long, default_value_t = 4)]
    pub p2p_processing_slots: usize,
    /// Absolute deadline for one authenticated frame, including a stalled partial body.
    #[arg(long, default_value_t = 30)]
    pub p2p_read_timeout_seconds: u64,
    #[arg(long, default_value_t = 10)]
    pub p2p_write_timeout_seconds: u64,
    #[arg(long, default_value_t = 60)]
    pub p2p_request_timeout_seconds: u64,
    #[arg(long, default_value_t = 5)]
    pub p2p_queue_timeout_seconds: u64,
    #[arg(long, default_value_t = 16)]
    pub p2p_rate_mib_per_second: usize,
}
impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_transaction_bytes: 8 * 1024 * 1024,
            pool_bytes: 64 * 1024 * 1024,
            proposal_target_bytes: 9 * 1024 * 1024,
            p2p_message_bytes: P2P_PAYLOAD_MAX,
            gossip_cache_bytes: 64 * 1024 * 1024,
            consensus_retained_bytes: 256 * 1024 * 1024,
            p2p_processing_slots: 4,
            p2p_read_timeout_seconds: 30,
            p2p_write_timeout_seconds: 10,
            p2p_request_timeout_seconds: 60,
            p2p_queue_timeout_seconds: 5,
            p2p_rate_mib_per_second: 16,
        }
    }
}
impl ResourceLimits {
    pub fn validate(&self) -> Result<()> {
        if self.max_transaction_bytes == 0
            || self.max_transaction_bytes > 8 * 1024 * 1024
            || self.proposal_target_bytes < self.max_transaction_bytes + 65536
            || self
                .proposal_target_bytes
                .checked_add(128 * 1024)
                .is_none_or(|n| n > self.p2p_message_bytes)
            || self.pool_bytes < self.max_transaction_bytes
            || self.pool_bytes > 256 * 1024 * 1024
            || self.p2p_message_bytes > P2P_PAYLOAD_MAX
            || !(self.p2p_message_bytes..=256 * 1024 * 1024).contains(&self.gossip_cache_bytes)
            || !(2 * self.p2p_message_bytes..=256 * 1024 * 1024)
                .contains(&self.consensus_retained_bytes)
            || !(1..=8).contains(&self.p2p_processing_slots)
            || !(1..=300).contains(&self.p2p_read_timeout_seconds)
            || !(1..=60).contains(&self.p2p_write_timeout_seconds)
            || !(1..=300).contains(&self.p2p_request_timeout_seconds)
            || !(1..=60).contains(&self.p2p_queue_timeout_seconds)
            || !(1..=128).contains(&self.p2p_rate_mib_per_second)
        {
            return Err(error("inconsistent node resource budgets; proposal plus certificate must fit the Besu-compatible P2P envelope"));
        }
        Ok(())
    }
    pub fn rpc_request_bytes(&self) -> usize {
        2 * self.max_transaction_bytes + 65536
    }
    pub fn queue_timeout(&self) -> Duration {
        Duration::from_secs(self.p2p_queue_timeout_seconds)
    }
}

pub(crate) struct GossipCache {
    entries: BTreeMap<B256, Arc<[u8]>>,
    order: VecDeque<B256>,
    bytes: usize,
    limit: usize,
}
impl GossipCache {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            limit,
        }
    }
    pub fn insert(&mut self, hash: B256, raw: Arc<[u8]>) {
        if self.entries.contains_key(&hash) || raw.len() > self.limit {
            return;
        }
        while self.bytes + raw.len() > self.limit {
            if let Some(old) = self.order.pop_front() {
                if let Some(v) = self.entries.remove(&old) {
                    self.bytes -= v.len();
                }
            } else {
                break;
            }
        }
        self.bytes += raw.len();
        self.order.push_back(hash);
        self.entries.insert(hash, raw);
    }
    pub fn get(&self, hash: B256) -> Option<Arc<[u8]>> {
        self.entries.get(&hash).cloned()
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}
