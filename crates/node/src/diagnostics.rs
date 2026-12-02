//! Read-only readiness assessment and bounded, process-local Prometheus metrics.
use crate::service::Node;
use qtsos_protocol::{keccak256, Address};
use serde_json::{json, Value};
use std::{
    fmt::Write,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct HealthConfig {
    pub max_head_age_seconds: u64,
}
impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            max_head_age_seconds: 30,
        }
    }
}
#[derive(Default)]
pub(crate) struct Gauge {
    active: AtomicU64,
    entered: AtomicU64,
}
impl Gauge {
    pub fn enter(self: &Arc<Self>) -> GaugeGuard {
        self.active.fetch_add(1, Ordering::Relaxed);
        self.entered.fetch_add(1, Ordering::Relaxed);
        GaugeGuard(self.clone())
    }
}
pub(crate) struct GaugeGuard(Arc<Gauge>);
impl Drop for GaugeGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}
const BOUNDS: [f64; 6] = [0.001, 0.01, 0.1, 1.0, 5.0, f64::INFINITY];
pub(crate) const RPC_CAPACITY: usize = 8;
#[derive(Default)]
struct Observations {
    count: u64,
    failures: u64,
    nanos: u128,
    buckets: [u64; 6],
}
#[derive(Default)]
pub(crate) struct Operation {
    values: Mutex<Observations>,
}
impl Operation {
    pub fn record(&self, start: Instant, success: bool) {
        let elapsed = start.elapsed();
        if let Ok(mut values) = self.values.lock() {
            values.count = values.count.saturating_add(1);
            values.failures = values.failures.saturating_add(u64::from(!success));
            values.nanos = values.nanos.saturating_add(elapsed.as_nanos());
            for (i, bound) in BOUNDS.iter().enumerate() {
                if elapsed.as_secs_f64() <= *bound {
                    values.buckets[i] = values.buckets[i].saturating_add(1);
                    break;
                }
            }
        }
    }
    fn render(&self, out: &mut String, name: &str, help: &str) {
        let Ok(values) = self.values.lock() else {
            return;
        };
        metric(out, &format!("{name}_total"), "counter", help, values.count);
        metric(
            out,
            &format!("{name}_failures_total"),
            "counter",
            "Failed operations.",
            values.failures,
        );
        let histogram = format!("{name}_duration_seconds");
        let _=writeln!(out,"# HELP {histogram} Completed operation latency in seconds.\n# TYPE {histogram} histogram");
        let mut cumulative = 0u64;
        for (i, bound) in BOUNDS.iter().enumerate() {
            cumulative = cumulative.saturating_add(values.buckets[i]);
            let label = if bound.is_infinite() {
                "+Inf".to_owned()
            } else {
                bound.to_string()
            };
            let _ = writeln!(out, "{histogram}_bucket{{le=\"{label}\"}} {cumulative}");
        }
        let _ = writeln!(
            out,
            "{histogram}_sum {}\n{histogram}_count {}",
            values.nanos as f64 / 1e9,
            values.count
        );
    }
}
pub(crate) struct Metrics {
    started: Instant,
    pub head: AtomicU64,
    pub stopping: AtomicBool,
    pub fatal: AtomicBool,
    signer_checked: AtomicU64,
    pub rpc: Operation,
    pub imports: Operation,
    pub submissions: Operation,
    pub imported_blocks: AtomicU64,
    pub admitted_transactions: AtomicU64,
    pub http_rejected: AtomicU64,
    pub p2p_read_timeouts: AtomicU64,
    pub p2p_write_timeouts: AtomicU64,
    pub p2p_queue_drops: AtomicU64,
    pub p2p_oversize: AtomicU64,
    pub p2p_rate_limited: AtomicU64,
    pub ws_errors: AtomicU64,
    pub ws_rejected: AtomicU64,
    pub ws_connections: Arc<Gauge>,
    pub ws_subscriptions: Arc<Gauge>,
    pub rpc_slots: Arc<Gauge>,
}
impl Metrics {
    pub fn new(head: u64) -> Self {
        Self {
            started: Instant::now(),
            head: AtomicU64::new(head),
            stopping: AtomicBool::new(false),
            fatal: AtomicBool::new(false),
            signer_checked: AtomicU64::new(0),
            rpc: Operation::default(),
            imports: Operation::default(),
            submissions: Operation::default(),
            imported_blocks: AtomicU64::new(0),
            admitted_transactions: AtomicU64::new(0),
            http_rejected: AtomicU64::new(0),
            p2p_read_timeouts: AtomicU64::new(0),
            p2p_write_timeouts: AtomicU64::new(0),
            p2p_queue_drops: AtomicU64::new(0),
            p2p_oversize: AtomicU64::new(0),
            p2p_rate_limited: AtomicU64::new(0),
            ws_errors: AtomicU64::new(0),
            ws_rejected: AtomicU64::new(0),
            ws_connections: Arc::default(),
            ws_subscriptions: Arc::default(),
            rpc_slots: Arc::default(),
        }
    }
    pub fn signer_checked(&self) {
        self.signer_checked
            .store(self.elapsed_millis().saturating_add(1), Ordering::Relaxed);
    }
    fn elapsed_millis(&self) -> u64 {
        self.started.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
    fn signer_check_age(&self) -> Option<f64> {
        let checked = load(&self.signer_checked);
        (checked != 0).then(|| self.elapsed_millis().saturating_sub(checked - 1) as f64 / 1000.0)
    }
    pub fn live(&self) -> bool {
        !self.stopping.load(Ordering::Acquire)
    }
}
fn load(value: &AtomicU64) -> u64 {
    value.load(Ordering::Relaxed)
}
fn gate(reasons: Vec<&str>) -> Value {
    json!({"ready":reasons.is_empty(),"reasons":reasons})
}

pub(crate) fn health(node: &Node) -> Value {
    let mut result = base_health(node);
    let state = match node.try_state() {
        Ok(Some(state)) => state,
        Ok(None) => return result,
        Err(_) => {
            result["rpc"] = gate(vec!["state_unavailable"]);
            return result;
        }
    };
    health_state(node, &state)
}
fn base_health(node: &Node) -> Value {
    let metrics = &node.metrics;
    json!({"format":"QTSOS_HEALTH_V1","client":"QTSOS","live":metrics.live(),"ready":false,"assessmentComplete":false,
        "uptimeSeconds":metrics.started.elapsed().as_secs_f64(),"headNumber":load(&metrics.head),
        "rpc":gate(vec!["state_busy"]),"sync":gate(vec!["state_busy"]),
        "validator":{"configured":null,"ready":false,"reasons":["state_busy"]}})
}
fn health_state(node: &Node, state: &crate::service::NodeState) -> Value {
    let metrics = &node.metrics;
    let mut result = base_health(node);
    let chain = &state.chain;
    let mut rpc_reasons = Vec::new();
    if load(&metrics.rpc_slots.active) >= RPC_CAPACITY as u64 {
        rpc_reasons.push("rpc_saturated");
    }
    if !metrics.live() {
        rpc_reasons.push("stopping");
    }
    if metrics.fatal.load(Ordering::Acquire) {
        rpc_reasons.push("runtime_failure");
    }
    if chain.ensure_signing_state_healthy().is_err() {
        rpc_reasons.push("chain_write_uncertain");
    }
    let pool = state.pool.status(chain);
    if pool.is_err() {
        rpc_reasons.push("pool_unavailable");
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let head = chain.head();
    let age = now.saturating_sub(head.timestamp);
    let validators = chain.pending_validators();
    let consensus = state
        .consensus
        .as_ref()
        .map(|e| e.status(chain))
        .unwrap_or_else(|| json!({"configured":false,"active":false}));
    let self_active = consensus["active"] == true;
    let singleton = self_active && validators.len() == 1;
    let bootstrap = singleton
        && head.number == 0
        && metrics.started.elapsed().as_secs() <= node.health_config.max_head_age_seconds;
    let mut sync_reasons = Vec::new();
    if !rpc_reasons.is_empty() {
        sync_reasons.push("rpc_unavailable");
    }
    if !bootstrap && age > node.health_config.max_head_age_seconds {
        sync_reasons.push("head_stale");
    }
    if head.timestamp > now.saturating_add(chain.spec().block_period.max(1)) {
        sync_reasons.push("head_in_future");
    }
    let mut highest = head.number;
    let mut known = 0;
    let mut connected = usize::from(self_active);
    let mut peer_count = 0;
    if let Ok(network) = node.network() {
        peer_count = network.peers.len();
        for peer in network.peers.values() {
            let address = Address::from_slice(&keccak256(peer.id.as_slice()).as_slice()[12..]);
            if validators.contains(&address)
                && Some(json!(address)) != consensus.get("address").cloned()
            {
                connected += 1;
            }
            if let Some(number) = peer.best_number {
                known += 1;
                highest = highest.max(number);
                if number == head.number && peer.best_hash != head.hash().unwrap_or_default() {
                    sync_reasons.push("peer_tip_conflict");
                }
            }
        }
    } else {
        sync_reasons.push("network_unavailable");
    }
    if known == 0 && !singleton {
        sync_reasons.push("no_peer_tip");
    }
    if highest > head.number {
        sync_reasons.push("behind_peer");
    }
    if state.sync_ceiling.is_some() {
        sync_reasons.push("bounded_sync");
    }
    sync_reasons.sort_unstable();
    sync_reasons.dedup();
    let quorum = (2 * validators.len()).div_ceil(3);
    let mut validator_reasons = Vec::new();
    if state.consensus.is_none() {
        validator_reasons.push("not_configured");
    } else {
        if !self_active {
            validator_reasons.push("not_in_validator_set");
        }
        if !sync_reasons.is_empty() {
            validator_reasons.push("sync_not_ready");
        }
        if connected < quorum {
            validator_reasons.push("quorum_not_connected");
        }
        if metrics.signer_check_age().is_none_or(|age| age > 10.0) {
            validator_reasons.push("signer_check_stale");
        }
        if consensus["height"].as_u64() != head.number.checked_add(1) {
            validator_reasons.push("signer_head_not_aligned");
        }
    }
    result["assessmentComplete"] = json!(true);
    result["rpc"] = gate(rpc_reasons);
    result["sync"] = gate(sync_reasons);
    result["validator"] = gate(validator_reasons);
    result["validator"]["configured"] = json!(state.consensus.is_some());
    result["validator"]["consensus"] = consensus;
    result["validator"]["signerCheckAgeSeconds"] = json!(metrics.signer_check_age());
    result["rules"] = json!(RulesProfile::from(chain.spec()));
    result["chainId"] = json!(chain.chain_id());
    result["genesisHash"] = json!(chain.genesis_hash().ok());
    result["networkId"] = json!(node.network().ok().map(|n| n.network_id));
    result["headHash"] = json!(head.hash().ok());
    result["headAgeSeconds"] = json!(age);
    result["maxHeadAgeSeconds"] = json!(node.health_config.max_head_age_seconds);
    result["highestKnownBlock"] = json!(highest);
    result["knownPeerTips"] = json!(known);
    result["peerCount"] = json!(peer_count);
    result["validatorCount"] = json!(validators.len());
    result["connectedValidatorCount"] = json!(connected);
    result["quorum"] = json!(quorum);
    result["pool"] = pool.ok().map(|p| json!(p)).unwrap_or(Value::Null);
    result["ready"] = json!(
        result["rpc"]["ready"] == true
            && result["sync"]["ready"] == true
            && (state.consensus.is_none() || result["validator"]["ready"] == true)
    );
    result
}
fn metric(out: &mut String, name: &str, kind: &str, help: &str, value: impl std::fmt::Display) {
    let _ = writeln!(
        out,
        "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}"
    );
}
pub(crate) fn prometheus(node: &Node, health: &Value) -> String {
    let m = &node.metrics;
    let mut out = String::new();
    for (name, value) in [
        ("qtsos_p2p_gossip_cache_bytes", node.gossip_bytes()),
        (
            "qtsos_p2p_inbound_slots_available",
            node.p2p_inbound.available_permits(),
        ),
        (
            "qtsos_p2p_outbound_slots_available",
            node.p2p_outbound.available_permits(),
        ),
    ] {
        metric(
            &mut out,
            name,
            "gauge",
            "Bounded P2P resource usage.",
            value,
        );
    }
    let _=writeln!(out,"# HELP qtsos_build_info Client build version.\n# TYPE qtsos_build_info gauge\nqtsos_build_info{{client=\"QTSOS\",version=\"{}\"}} 1",env!("CARGO_PKG_VERSION"));
    metric(
        &mut out,
        "qtsos_rpc_slots_in_use",
        "gauge",
        "Shared RPC permits held by HTTP admission or WebSocket work.",
        load(&m.rpc_slots.active),
    );
    metric(
        &mut out,
        "qtsos_runtime_failure",
        "gauge",
        "A fatal node service failure was observed.",
        u8::from(m.fatal.load(Ordering::Acquire)),
    );
    metric(
        &mut out,
        "qtsos_uptime_seconds",
        "gauge",
        "Process uptime in seconds.",
        m.started.elapsed().as_secs_f64(),
    );
    metric(
        &mut out,
        "qtsos_live",
        "gauge",
        "Process accepts requests and is not stopping.",
        u8::from(m.live()),
    );
    metric(
        &mut out,
        "qtsos_health_assessment_complete",
        "gauge",
        "Readiness snapshot obtained the chain state without waiting.",
        u8::from(health["assessmentComplete"] == true),
    );
    for (name, path) in [
        ("qtsos_rpc_ready", "rpc"),
        ("qtsos_sync_ready", "sync"),
        ("qtsos_validator_ready", "validator"),
    ] {
        metric(
            &mut out,
            name,
            "gauge",
            "Current readiness assessment.",
            u8::from(health[path]["ready"] == true),
        );
    }
    for (name, path) in [
        ("qtsos_head_number", "headNumber"),
        ("qtsos_head_age_seconds", "headAgeSeconds"),
        ("qtsos_peers", "peerCount"),
        ("qtsos_connected_validators", "connectedValidatorCount"),
        ("qtsos_consensus_quorum", "quorum"),
    ] {
        if let Some(value) = health[path].as_u64() {
            metric(
                &mut out,
                name,
                "gauge",
                "Latest observed node state.",
                value,
            );
        }
    }
    for (name, path) in [
        ("qtsos_pool_pending", "pending"),
        ("qtsos_pool_queued", "queued"),
        ("qtsos_pool_bytes", "bytes"),
    ] {
        if let Some(value) = health["pool"][path].as_u64() {
            metric(
                &mut out,
                name,
                "gauge",
                "Current transaction pool state.",
                value,
            );
        }
    }
    for (name, path) in [
        ("qtsos_consensus_round", "round"),
        ("qtsos_signer_lease_epoch", "signerEpoch"),
        ("qtsos_proposed_blocks_total", "proposedBlocks"),
        ("qtsos_consensus_committed_blocks_total", "committedBlocks"),
        ("qtsos_round_changes_total", "roundChangesSent"),
    ] {
        if let Some(value) = health["validator"]["consensus"][path].as_u64() {
            metric(
                &mut out,
                name,
                if name.ends_with("total") {
                    "counter"
                } else {
                    "gauge"
                },
                "Consensus process state.",
                value,
            );
        }
    }
    metric(
        &mut out,
        "qtsos_active_blocking_jobs",
        "gauge",
        "Tracked node work including RPC and execution.",
        node.active_jobs(),
    );
    for (name, value) in [
        ("qtsos_imported_blocks_total", &m.imported_blocks),
        (
            "qtsos_admitted_transactions_total",
            &m.admitted_transactions,
        ),
        ("qtsos_http_rejected_total", &m.http_rejected),
        ("qtsos_p2p_read_timeouts_total", &m.p2p_read_timeouts),
        ("qtsos_p2p_write_timeouts_total", &m.p2p_write_timeouts),
        ("qtsos_p2p_queue_drops_total", &m.p2p_queue_drops),
        ("qtsos_p2p_oversize_total", &m.p2p_oversize),
        ("qtsos_p2p_rate_limited_total", &m.p2p_rate_limited),
        ("qtsos_ws_errors_total", &m.ws_errors),
        ("qtsos_ws_rejected_total", &m.ws_rejected),
    ] {
        metric(
            &mut out,
            name,
            "counter",
            "Process-local event count.",
            load(value),
        );
    }
    for (name, gauge) in [
        ("qtsos_ws_connections", &m.ws_connections),
        ("qtsos_ws_subscriptions", &m.ws_subscriptions),
    ] {
        metric(
            &mut out,
            name,
            "gauge",
            "Currently allocated WebSocket resources.",
            load(&gauge.active),
        );
        metric(
            &mut out,
            &format!("{name}_total"),
            "counter",
            "Allocated WebSocket resources since process start.",
            load(&gauge.entered),
        );
    }
    m.rpc.render(
        &mut out,
        "qtsos_rpc_requests",
        "JSON-RPC requests processed.",
    );
    m.imports.render(
        &mut out,
        "qtsos_block_import_attempts",
        "Block validation, execution and commit attempts, including duplicates.",
    );
    m.submissions.render(
        &mut out,
        "qtsos_transaction_submissions",
        "Transaction admission attempts, including duplicates.",
    );
    out
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PreflightPhase {
    Warmup,
    Validator,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Checkpoint {
    pub number: u64,
    pub hash: qtsos_protocol::B256,
    pub state_root: qtsos_protocol::B256,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RulesProfile {
    pub profile: String,
    pub block_period_seconds: u64,
    pub request_timeout_seconds: u64,
    pub epoch_length: u64,
    pub contract_size_limit: u64,
    pub mining_beneficiary: Option<Address>,
}
impl From<&qtsos_protocol::ChainSpec> for RulesProfile {
    fn from(spec: &qtsos_protocol::ChainSpec) -> Self {
        Self {
            profile: "london-qbft-header-v1".into(),
            block_period_seconds: spec.block_period,
            request_timeout_seconds: spec.request_timeout,
            epoch_length: spec.epoch_length,
            contract_size_limit: spec.contract_size_limit as u64,
            mining_beneficiary: spec.mining_beneficiary,
        }
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreflightRequest {
    pub chain_id: u64,
    pub network_id: u64,
    pub genesis_hash: qtsos_protocol::B256,
    pub validator: Address,
    pub phase: PreflightPhase,
    pub rules: RulesProfile,
    pub checkpoint: Checkpoint,
    #[serde(default)]
    pub require_independent_signer: bool,
}
pub(crate) fn preflight(node: &Node, request: &PreflightRequest) -> crate::Result<Value> {
    let state = node.state()?;
    let mut reasons = Vec::new();
    if request.phase == PreflightPhase::Warmup && state.consensus.is_some() {
        reasons.push("warmup_validator_configured");
    }
    let signer_available = if request.phase == PreflightPhase::Validator {
        state
            .consensus
            .as_ref()
            .map(|engine| engine.check_signer(&state.chain).is_ok())
    } else {
        None
    };
    if signer_available == Some(true) {
        node.metrics.signer_checked();
    }
    if signer_available == Some(false) {
        node.metrics.signer_checked.store(0, Ordering::Relaxed);
        reasons.push("signer_unavailable");
    }
    let health = health_state(node, &state);
    if health["rpc"]["ready"] != true {
        reasons.push("rpc_not_ready");
    }
    if health["sync"]["ready"] != true {
        reasons.push("sync_not_ready");
    }
    if RulesProfile::from(state.chain.spec()) != request.rules {
        reasons.push("rules_mismatch");
    }
    if state.chain.chain_id() != request.chain_id {
        reasons.push("chain_id_mismatch");
    }
    if node.network()?.network_id != request.network_id {
        reasons.push("network_id_mismatch");
    }
    if state.chain.genesis_hash()? != request.genesis_hash {
        reasons.push("genesis_mismatch");
    }
    if !state
        .chain
        .pending_validators()
        .contains(&request.validator)
    {
        reasons.push("validator_not_authorized");
    }
    let checkpoint_match = if request.checkpoint.number <= state.chain.head().number {
        let header = state.chain.block(request.checkpoint.number)?.header;
        header.hash()? == request.checkpoint.hash
            && header.state_root == request.checkpoint.state_root
    } else {
        false
    };
    if !checkpoint_match {
        reasons.push("checkpoint_mismatch");
    }
    if request.phase == PreflightPhase::Validator {
        if state.consensus.is_none() {
            reasons.push("validator_not_configured");
        }
        if health["validator"]["ready"] != true {
            reasons.push("validator_not_ready");
        }
        let status = &health["validator"]["consensus"];
        if status["address"] != json!(request.validator) {
            reasons.push("validator_identity_mismatch");
        }
        if request.require_independent_signer && status["independentSigner"] != true {
            reasons.push("independent_signer_required");
        }
    }
    Ok(
        json!({"format":"QTSOS_PREFLIGHT_V1","phase":request.phase,"eligible":reasons.is_empty(),"reasons":reasons,
        "expected":request,"checkpointMatch":checkpoint_match,"health":health,
        "oldInstanceExclusivity":"external","scope":"local eligibility at assessment time; not a signing authorization"}),
    )
}
