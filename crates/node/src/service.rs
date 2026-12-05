use crate::{error, pool::TransactionPool, Result};
use alloy_primitives::B512;
use qtsos_chain::{Chain, ImportReport};
use qtsos_protocol::{Block, B256};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
};
use tokio::sync::broadcast;

pub(crate) struct NodeState {
    pub chain: Chain,
    pub pool: TransactionPool,
    pub sync_ceiling: Option<u64>,
    pub consensus: Option<crate::consensus::Engine>,
    pub rpc_sequence: u128,
    pub filters: crate::server::filters::Filters,
}
#[derive(Clone)]
pub(crate) enum RpcEventKind {
    Pending(B256),
    Block { hash: B256, number: u64 },
}
#[derive(Clone)]
pub(crate) struct RpcEvent {
    pub sequence: u128,
    pub kind: RpcEventKind,
}
#[derive(Clone)]
pub(crate) enum Event {
    Consensus {
        code: u8,
        hash: B256,
        origin: Option<B512>,
    },
    Transaction {
        hash: B256,
        origin: Option<B512>,
    },
    Block {
        hash: B256,
        number: u64,
        origin: Option<B512>,
    },
}
#[derive(Clone, serde::Serialize)]
pub(crate) struct PeerInfo {
    pub id: B512,
    pub client: String,
    pub incoming: bool,
    pub best_hash: B256,
    pub best_number: Option<u64>,
}
pub(crate) struct NetworkInfo {
    pub network_id: u64,
    pub enode: String,
    pub peers: BTreeMap<B512, PeerInfo>,
    pub starting_block: u64,
}
pub(crate) struct Node {
    state: Mutex<NodeState>,
    pub network: Mutex<NetworkInfo>,
    pub events: broadcast::Sender<Event>,
    pub rpc_events: broadcast::Sender<RpcEvent>,
    active: AtomicUsize,
    idle: tokio::sync::Notify,
    consensus_failed: AtomicBool,
    pub metrics: Arc<crate::diagnostics::Metrics>,
    pub health_config: crate::diagnostics::HealthConfig,
    pub resources: crate::resources::ResourceLimits,
    gossip: Mutex<crate::resources::GossipCache>,
    pub p2p_inbound: Arc<tokio::sync::Semaphore>,
    pub p2p_outbound: Arc<tokio::sync::Semaphore>,
}
impl Node {
    pub fn new(
        chain: Chain,
        pool: TransactionPool,
        network_id: u64,
        max_sync_blocks: Option<u64>,
        health_config: crate::diagnostics::HealthConfig,
        resources: crate::resources::ResourceLimits,
        filter_config: crate::server::filters::FilterConfig,
    ) -> Result<Arc<Self>> {
        let starting_block = chain.head().number;
        let sync_ceiling = max_sync_blocks
            .map(|count| {
                starting_block
                    .checked_add(count)
                    .ok_or_else(|| error("sync ceiling overflow"))
            })
            .transpose()?;
        let (events, _) = broadcast::channel(256);
        let (rpc_events, _) = broadcast::channel(256);
        Ok(Arc::new(Self {
            state: Mutex::new(NodeState {
                chain,
                pool,
                sync_ceiling,
                consensus: None,
                rpc_sequence: 0,
                filters: crate::server::filters::Filters::new(filter_config),
            }),
            network: Mutex::new(NetworkInfo {
                network_id,
                enode: String::new(),
                peers: BTreeMap::new(),
                starting_block,
            }),
            events,
            rpc_events,
            active: AtomicUsize::new(0),
            idle: tokio::sync::Notify::new(),
            consensus_failed: AtomicBool::new(false),
            metrics: Arc::new(crate::diagnostics::Metrics::new(starting_block)),
            health_config,
            gossip: Mutex::new(crate::resources::GossipCache::new(
                resources.gossip_cache_bytes,
            )),
            p2p_inbound: Arc::new(tokio::sync::Semaphore::new(resources.p2p_processing_slots)),
            p2p_outbound: Arc::new(tokio::sync::Semaphore::new(resources.p2p_processing_slots)),
            resources,
        }))
    }
    pub fn state(&self) -> Result<MutexGuard<'_, NodeState>> {
        self.state
            .lock()
            .map_err(|_| error("node state lock poisoned"))
    }
    pub fn try_state(&self) -> Result<Option<MutexGuard<'_, NodeState>>> {
        match self.state.try_lock() {
            Ok(state) => Ok(Some(state)),
            Err(std::sync::TryLockError::WouldBlock) => Ok(None),
            Err(_) => Err(error("node state lock poisoned")),
        }
    }
    pub fn active_jobs(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
    fn cache_gossip(&self, raw: Vec<u8>) -> Result<B256> {
        let hash = qtsos_protocol::keccak256(&raw);
        self.gossip
            .lock()
            .map_err(|_| error("gossip cache lock poisoned"))?
            .insert(hash, raw.into());
        Ok(hash)
    }
    pub fn gossip(&self, hash: B256) -> Result<Option<Arc<[u8]>>> {
        Ok(self
            .gossip
            .lock()
            .map_err(|_| error("gossip cache lock poisoned"))?
            .get(hash))
    }
    pub fn gossip_bytes(&self) -> usize {
        self.gossip.try_lock().map(|c| c.bytes()).unwrap_or(0)
    }
    pub fn configure_validator(
        &self,
        root: &std::path::Path,
        config: crate::consensus::ValidatorConfig,
        key: secp256k1::SecretKey,
    ) -> Result<()> {
        let mut state = self.state()?;
        if state.sync_ceiling.is_some() {
            return Err(error("active ShieldBFT cannot use a fixed sync ceiling"));
        }
        state.consensus = Some(crate::consensus::Engine::open(
            root,
            &state.chain,
            key,
            config.vote_rpc,
        )?);
        if let Some(engine) = &mut state.consensus {
            engine.set_limits(self.resources.clone())?;
        }
        self.metrics.signer_checked();
        Ok(())
    }
    pub fn configure_remote_validator(
        &self,
        client: crate::signer::Client,
        vote_rpc: bool,
    ) -> Result<()> {
        let mut state = self.state()?;
        if state.sync_ceiling.is_some() {
            return Err(error("active ShieldBFT cannot use a fixed sync ceiling"));
        }
        state.consensus = Some(crate::consensus::Engine::open_remote(
            &state.chain,
            client,
            vote_rpc,
        )?);
        if let Some(engine) = &mut state.consensus {
            engine.set_limits(self.resources.clone())?;
        }
        self.metrics.signer_checked();
        Ok(())
    }
    pub fn has_validator(&self) -> Result<bool> {
        Ok(self.state()?.consensus.is_some())
    }
    pub fn validator_signing(&self) -> Result<bool> {
        let state = self.state()?;
        Ok(state
            .consensus
            .as_ref()
            .is_some_and(|e| e.active(&state.chain)))
    }
    fn now() -> Result<u64> {
        Ok(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs())
    }
    pub fn consensus_tick(&self) -> Result<()> {
        if self.consensus_failed.load(Ordering::Acquire) {
            return Err(error(
                "ShieldBFT finalization failed; refusing further signing",
            ));
        }
        let mut state = self.state()?;
        let NodeState {
            chain,
            pool,
            consensus,
            ..
        } = &mut *state;
        let actions = if let Some(engine) = consensus {
            pool.revalidate(chain)?;
            let actions = engine.tick(chain, pool, Self::now()?)?;
            self.metrics.signer_checked();
            actions
        } else {
            Vec::new()
        };
        drop(state);
        self.consensus_actions(actions)
    }
    pub fn consensus_receive(&self, code: u8, raw: Vec<u8>, origin: B512) -> Result<()> {
        let mut state = self.state()?;
        if self.consensus_failed.load(Ordering::Acquire) {
            return Err(error(
                "ShieldBFT finalization failed; refusing further signing",
            ));
        }
        let NodeState {
            chain, consensus, ..
        } = &mut *state;
        let (actions, relay) = if let Some(engine) = consensus {
            let actions = engine.receive(chain, code, &raw, Self::now()?)?;
            (actions, engine.current_message(code, &raw)?)
        } else {
            return Ok(());
        };
        drop(state);
        if relay {
            let hash = self.cache_gossip(raw)?;
            let _ = self.events.send(Event::Consensus {
                code,
                hash,
                origin: Some(origin),
            });
        }
        self.consensus_actions(actions)
    }
    fn consensus_actions(&self, actions: Vec<crate::consensus::Action>) -> Result<()> {
        for action in actions {
            match action {
                crate::consensus::Action::Send { code, raw } => {
                    let hash = self.cache_gossip(raw)?;
                    let _ = self.events.send(Event::Consensus {
                        code,
                        hash,
                        origin: None,
                    });
                }
                crate::consensus::Action::Finalize(block) => {
                    let imported = match self.import(&block, None) {
                        Ok(value) => value,
                        Err(error) => {
                            self.consensus_failed.store(true, Ordering::Release);
                            self.metrics.fatal.store(true, Ordering::Release);
                            return Err(error);
                        }
                    };
                    if let Some(report) = imported {
                        eprintln!(
                            "QTSOS committed #{} {} (ShieldBFT quorum, execution verified)",
                            report.number, report.hash
                        );
                    }
                }
            }
        }
        Ok(())
    }
    pub async fn wait_idle(&self) {
        while self.active.load(Ordering::Acquire) != 0 {
            self.idle.notified().await;
        }
    }
    pub fn network(&self) -> Result<MutexGuard<'_, NetworkInfo>> {
        self.network
            .lock()
            .map_err(|_| error("network state lock poisoned"))
    }
    pub fn submit(&self, raw: Vec<u8>, origin: Option<B512>) -> Result<B256> {
        let start = std::time::Instant::now();
        let result = self.submit_inner(raw, origin);
        self.metrics.submissions.record(start, result.is_ok());
        result
    }
    pub fn submit_hybrid(&self, envelope: qtsos_protocol::auth::HybridEnvelope) -> Result<B256> {
        let start = std::time::Instant::now();
        let result = (|| {
            let mut state = self.state()?;
            let NodeState { chain, pool, .. } = &mut *state;
            pool.revalidate(chain)?;
            let (hash, new) = pool.insert_hybrid(envelope, chain)?;
            if new {
                self.metrics
                    .admitted_transactions
                    .fetch_add(1, Ordering::Relaxed);
                self.publish_rpc(&mut state, RpcEventKind::Pending(hash));
            }
            // Raw eth transaction gossip cannot carry the witness. Header/block sync still does.
            Ok(hash)
        })();
        self.metrics.submissions.record(start, result.is_ok());
        result
    }
    fn submit_inner(&self, raw: Vec<u8>, origin: Option<B512>) -> Result<B256> {
        let mut state = self.state()?;
        let NodeState { chain, pool, .. } = &mut *state;
        pool.revalidate(chain)?;
        let (hash, new) = pool.insert(raw.clone(), chain)?;
        let gossip = chain.spec().hybrid.is_none();
        if new {
            self.metrics
                .admitted_transactions
                .fetch_add(1, Ordering::Relaxed);
            self.publish_rpc(&mut state, RpcEventKind::Pending(hash));
        }
        drop(state);
        if new && gossip {
            let _ = self.events.send(Event::Transaction { hash, origin });
        }
        Ok(hash)
    }
    pub fn import(&self, block: &Block, origin: Option<B512>) -> Result<Option<ImportReport>> {
        let start = std::time::Instant::now();
        let result = self.import_inner(block, origin);
        self.metrics.imports.record(start, result.is_ok());
        result
    }
    fn import_inner(&self, block: &Block, origin: Option<B512>) -> Result<Option<ImportReport>> {
        let mut state = self.state()?;
        if state
            .sync_ceiling
            .is_some_and(|limit| block.header.number > limit)
        {
            return Ok(None);
        }
        if block.header.number <= state.chain.head().number {
            block.verify_body()?;
            if state.chain.block(block.header.number)?.header.hash()? != block.header.hash()? {
                return Err(error("peer conflicts with the local finalized chain"));
            }
            return Ok(None);
        }
        let NodeState { chain, pool, .. } = &mut *state;
        let report = chain.import(block)?;
        self.metrics.imported_blocks.fetch_add(1, Ordering::Relaxed);
        self.metrics.head.store(report.number, Ordering::Relaxed);
        // Committed nonces invalidate all mined transactions, including replaced
        // hashes. If a crash precedes this cleanup, recovery repeats it.
        pool.revalidate(chain)?;
        let event = Event::Block {
            hash: report.hash,
            number: report.number,
            origin,
        };
        self.publish_rpc(
            &mut state,
            RpcEventKind::Block {
                hash: report.hash,
                number: report.number,
            },
        );
        drop(state);
        let _ = self.events.send(event);
        Ok(Some(report))
    }
    // The chain/pool lock orders durable acceptance against subscription cutoffs.
    fn publish_rpc(&self, state: &mut NodeState, kind: RpcEventKind) {
        if let RpcEventKind::Pending(hash) = &kind {
            state.filters.record_pending(*hash);
        }
        state.rpc_sequence += 1;
        let _ = self.rpc_events.send(RpcEvent {
            sequence: state.rpc_sequence,
            kind,
        });
    }
    pub fn register(self: &Arc<Self>, peer: PeerInfo) -> Result<PeerRegistration> {
        let mut network = self.network()?;
        if network.peers.contains_key(&peer.id) {
            return Err(error("duplicate peer identity"));
        }
        let id = peer.id;
        network.peers.insert(id, peer);
        Ok(PeerRegistration {
            node: self.clone(),
            id,
        })
    }
}
pub(crate) struct PeerRegistration {
    node: Arc<Node>,
    id: B512,
}
impl Drop for PeerRegistration {
    fn drop(&mut self) {
        if let Ok(mut network) = self.node.network.lock() {
            network.peers.remove(&self.id);
        }
    }
}
pub(crate) async fn blocking<T: Send + 'static>(
    node: Arc<Node>,
    action: impl FnOnce(&Node) -> Result<T> + Send + 'static,
) -> Result<T> {
    node.active.fetch_add(1, Ordering::AcqRel);
    let guard = ActiveTask(node.clone());
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        action(&node)
    })
    .await
    .map_err(|e| error(format!("node task failed: {e}")))?
}
struct ActiveTask(Arc<Node>);
impl Drop for ActiveTask {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_one();
        }
    }
}
