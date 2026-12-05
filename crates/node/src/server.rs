use crate::{
    error, rpc_types as model,
    service::{blocking, Node},
    Result,
};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, OriginalUri, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use qtsos_chain::{CallRequest, Chain, StateAt};
use qtsos_protocol::{shieldbft::ExtraData, Address, B256, U256};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{watch, OwnedSemaphorePermit, Semaphore},
};
pub(crate) mod filters;
mod queries;
pub(crate) mod websocket;

const MAX_BATCH: usize = 32;
const MAX_CALL_GAS: u64 = 5_000_000;
#[derive(Clone)]
struct HttpState {
    node: Arc<Node>,
    origins: Arc<Vec<String>>,
    websocket: websocket::Shared,
}
#[derive(Clone)]
struct IngressState {
    slots: Arc<Semaphore>,
    metrics: Arc<crate::diagnostics::Metrics>,
    rpc: bool,
}
struct IngressPermit {
    _slot: OwnedSemaphorePermit,
    _usage: Option<crate::diagnostics::GaugeGuard>,
}
#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}
impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
    fn params() -> Self {
        Self::new(-32602, "invalid params")
    }
    fn response(self, id: Value) -> Value {
        let mut error = json!({"code":self.code,"message":self.message});
        if let Some(data) = self.data {
            error["data"] = data;
        }
        json!({"jsonrpc":"2.0","id":id,"error":error})
    }
}
impl From<Box<dyn std::error::Error + Send + Sync>> for RpcError {
    fn from(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        if let Some(qtsos_chain::Error::LimitExceeded(message)) =
            error.downcast_ref::<qtsos_chain::Error>()
        {
            return Self::new(-32005, message.clone());
        }
        Self::new(-32000, error.to_string())
    }
}
impl From<qtsos_chain::Error> for RpcError {
    fn from(error: qtsos_chain::Error) -> Self {
        match error {
            qtsos_chain::Error::LimitExceeded(message) => Self::new(-32005, message),
            qtsos_chain::Error::StateUnavailable {
                requested,
                earliest,
                latest,
            } => Self {
                code: -32001,
                message: "historical state unavailable".into(),
                data: Some(
                    json!({"requestedBlock":model::quantity(requested), "earliestAvailableBlock":model::quantity(earliest), "latestAvailableBlock":model::quantity(latest)}),
                ),
            },
            other => Self::new(-32000, other.to_string()),
        }
    }
}
impl From<qtsos_protocol::Error> for RpcError {
    fn from(error: qtsos_protocol::Error) -> Self {
        Self::new(-32000, error.to_string())
    }
}
type RpcResult<T> = std::result::Result<T, RpcError>;
fn arg(params: &[Value], index: usize) -> RpcResult<&Value> {
    params.get(index).ok_or_else(RpcError::params)
}
fn string(value: &Value) -> RpcResult<&str> {
    value.as_str().ok_or_else(RpcError::params)
}
fn numeric(value: &Value) -> RpcResult<U256> {
    let text = string(value)?;
    let digits = text.strip_prefix("0x").ok_or_else(RpcError::params)?;
    if digits.is_empty() || (digits.len() > 1 && digits.starts_with('0')) {
        return Err(RpcError::params());
    }
    U256::from_str_radix(digits, 16).map_err(|_| RpcError::params())
}
fn address(value: &Value) -> RpcResult<Address> {
    string(value)?.parse().map_err(|_| RpcError::params())
}
fn hash(value: &Value) -> RpcResult<B256> {
    string(value)?.parse().map_err(|_| RpcError::params())
}
fn bytes(value: &Value, max: usize) -> RpcResult<Vec<u8>> {
    qtsos_protocol::decode_hex(string(value)?, max).map_err(|_| RpcError::params())
}
fn number(value: &Value, chain: &Chain) -> RpcResult<u64> {
    match string(value)? {
        "latest" | "safe" | "finalized" => Ok(chain.head().number),
        "earliest" => Ok(0),
        "pending" => Err(RpcError::new(
            -32001,
            "pending block/state is not materialized",
        )),
        _ => numeric(value)?.try_into().map_err(|_| RpcError::params()),
    }
}
/// Resolve EIP-1898 selectors independently of whether state is retained.
fn selected_number(value: &Value, chain: &Chain) -> RpcResult<Option<u64>> {
    if let Value::Object(object) = value {
        if object
            .keys()
            .any(|k| !matches!(k.as_str(), "blockHash" | "blockNumber" | "requireCanonical"))
        {
            return Err(RpcError::params());
        }
        match (object.get("blockHash"), object.get("blockNumber")) {
            (Some(id), None) => {
                if object
                    .get("requireCanonical")
                    .is_some_and(|v| !v.is_boolean())
                {
                    return Err(RpcError::params());
                }
                Ok(chain
                    .block_by_hash(hash(id)?)?
                    .map(|block| block.header.number))
            }
            (None, Some(n)) if !object.contains_key("requireCanonical") => Ok(Some(
                numeric(n)?.try_into().map_err(|_| RpcError::params())?,
            )),
            _ => Err(RpcError::params()),
        }
    } else {
        Ok(Some(number(value, chain)?))
    }
}
fn state_at<'a>(value: Option<&Value>, chain: &'a Chain) -> RpcResult<StateAt<'a>> {
    let height = value
        .map(|value| selected_number(value, chain))
        .transpose()?
        .unwrap_or(Some(chain.head().number))
        .ok_or_else(|| RpcError::new(-32001, "block unavailable"))?;
    Ok(chain.state_at(height)?)
}
fn proof_key(value: &Value) -> RpcResult<U256> {
    let text = string(value)?
        .strip_prefix("0x")
        .ok_or_else(RpcError::params)?;
    if text.is_empty() || text.len() > 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::params());
    }
    U256::from_str_radix(text, 16).map_err(|_| RpcError::params())
}
fn call_request(
    value: &Value,
    chain: &Chain,
    header: &qtsos_protocol::Header,
) -> RpcResult<CallRequest> {
    let obj = value.as_object().ok_or_else(RpcError::params)?;
    if obj.keys().any(|key| {
        !matches!(
            key.as_str(),
            "from"
                | "to"
                | "value"
                | "data"
                | "input"
                | "gas"
                | "gasPrice"
                | "maxFeePerGas"
                | "maxPriorityFeePerGas"
                | "chainId"
                | "accessList"
        )
    }) {
        return Err(RpcError::params());
    }
    let input = match (obj.get("input"), obj.get("data")) {
        (Some(input), Some(data)) if input != data => return Err(RpcError::params()),
        (Some(input), _) | (_, Some(input)) => bytes(input, 128 * 1024)?,
        _ => Vec::new(),
    };
    let gas = obj
        .get("gas")
        .map(numeric)
        .transpose()?
        .map(|g| u64::try_from(g).map_err(|_| RpcError::params()))
        .transpose()?
        .unwrap_or(MAX_CALL_GAS.min(header.gas_limit));
    if gas == 0 || gas > MAX_CALL_GAS {
        return Err(RpcError::new(-32005, "RPC call gas limit exceeded"));
    }
    if obj.contains_key("gasPrice")
        && (obj.contains_key("maxFeePerGas") || obj.contains_key("maxPriorityFeePerGas"))
    {
        return Err(RpcError::params());
    }
    if let Some(id) = obj.get("chainId") {
        if numeric(id)? != U256::from(chain.chain_id()) {
            return Err(RpcError::params());
        }
    }
    let mut access_list = Vec::new();
    if let Some(list) = obj.get("accessList") {
        for entry in list.as_array().ok_or_else(RpcError::params)? {
            let account = address(&entry["address"])?;
            let keys = entry["storageKeys"]
                .as_array()
                .ok_or_else(RpcError::params)?
                .iter()
                .map(hash)
                .collect::<RpcResult<Vec<_>>>()?;
            access_list.push((account, keys));
        }
    }
    let priority_fee = obj
        .get("maxPriorityFeePerGas")
        .map(numeric)
        .transpose()?
        .or_else(|| obj.contains_key("maxFeePerGas").then_some(U256::ZERO));
    let gas_price = obj
        .get("gasPrice")
        .or_else(|| obj.get("maxFeePerGas"))
        .map(numeric)
        .transpose()?
        .or_else(|| priority_fee.map(|priority| header.base_fee.saturating_add(priority)));
    Ok(CallRequest {
        from: obj
            .get("from")
            .map(address)
            .transpose()?
            .unwrap_or(Address::ZERO),
        to: obj
            .get("to")
            .filter(|value| !value.is_null())
            .map(address)
            .transpose()?,
        value: obj
            .get("value")
            .map(numeric)
            .transpose()?
            .unwrap_or_default(),
        input,
        gas,
        gas_price,
        priority_fee,
        access_list,
    })
}

fn execute(node: &Node, method: &str, params: &[Value], reply: bool) -> RpcResult<Value> {
    if method == "qtsos_health" {
        if !params.is_empty() {
            return Err(RpcError::params());
        }
        return Ok(crate::diagnostics::health(node));
    }
    if method == "qtsos_preflight" {
        if params.len() != 1 {
            return Err(RpcError::params());
        }
        let request: crate::diagnostics::PreflightRequest =
            serde_json::from_value(params[0].clone()).map_err(|_| RpcError::params())?;
        if request.phase == crate::diagnostics::PreflightPhase::Warmup
            && request.require_independent_signer
        {
            return Err(RpcError::params());
        }
        return Ok(crate::diagnostics::preflight(node, &request)?);
    }
    if method == "eth_sendRawTransaction" {
        let raw = bytes(arg(params, 0)?, node.resources.max_transaction_bytes)?;
        return Ok(json!(node.submit(raw, None)?));
    }
    if method == "qtsos_sendHybridTransaction" {
        let raw = bytes(arg(params, 0)?, qtsos_protocol::auth::MAX_ENVELOPE_BYTES)?;
        return Ok(json!(node.submit_hybrid(
            qtsos_protocol::auth::HybridEnvelope::decode(&raw)?
        )?));
    }
    if method == "qtsos_getHybridState" {
        let state = node.state()?;
        return Ok(state
            .chain
            .hybrid_summary(params.first().map(address).transpose()?)?);
    }
    let mut state = node.state()?;
    let sync_ceiling = state.sync_ceiling;
    let crate::service::NodeState {
        chain,
        pool,
        consensus,
        filters,
        ..
    } = &mut *state;
    match method {
        "eth_newFilter"
        | "eth_newBlockFilter"
        | "eth_newPendingTransactionFilter"
        | "eth_getFilterChanges"
        | "eth_getFilterLogs"
        | "eth_uninstallFilter" => filters.execute(method, params, chain, reply),
        "web3_clientVersion" => Ok(json!(concat!(
            "QTSOS/v",
            env!("CARGO_PKG_VERSION"),
            "/rust"
        ))),
        "web3_sha3" => Ok(json!(qtsos_protocol::keccak256(bytes(
            arg(params, 0)?,
            1024 * 1024
        )?))),
        "net_version" => Ok(json!(node.network()?.network_id.to_string())),
        "net_peerCount" => Ok(model::quantity(node.network()?.peers.len() as u64)),
        "net_listening" => Ok(json!(true)),
        "eth_chainId" => Ok(model::quantity(chain.chain_id())),
        "eth_blockNumber" => Ok(model::quantity(chain.head().number)),
        "eth_accounts" => Ok(json!([])),
        "eth_protocolVersion" => Ok(model::quantity(68u64)),
        "eth_syncing" => {
            let network = node.network()?;
            let highest = network
                .peers
                .values()
                .filter_map(|peer| peer.best_number)
                .max()
                .unwrap_or(chain.head().number);
            Ok(if highest > chain.head().number {
                json!({"startingBlock":model::quantity(network.starting_block),"currentBlock":model::quantity(chain.head().number),"highestBlock":model::quantity(highest)})
            } else {
                json!(false)
            })
        }
        "eth_getBalance" | "eth_getCode" | "eth_getTransactionCount" => {
            let who = address(arg(params, 0)?)?;
            if method == "eth_getTransactionCount"
                && params.get(1).and_then(Value::as_str) == Some("pending")
            {
                pool.revalidate(chain)?;
                return Ok(model::quantity(pool.pending_nonce(chain, who)?));
            }
            let state = state_at(params.get(1), chain)?;
            let account = state.account_info(who)?;
            Ok(match method {
                "eth_getBalance" => model::quantity(account.map(|a| a.balance).unwrap_or_default()),
                "eth_getCode" => model::data(&state.code(who)?),
                _ => model::quantity(account.map(|a| a.nonce).unwrap_or(0)),
            })
        }
        "eth_getStorageAt" => {
            let who = address(arg(params, 0)?)?;
            let slot = numeric(arg(params, 1)?)?;
            let state = state_at(params.get(2), chain)?;
            Ok(model::data(&state.storage(who, slot)?.to_be_bytes::<32>()))
        }
        "eth_getProof" => {
            let who = address(arg(params, 0)?)?;
            let keys = arg(params, 1)?.as_array().ok_or_else(RpcError::params)?;
            if keys.len() > qtsos_chain::MAX_PROOF_STORAGE_KEYS {
                return Err(RpcError::new(-32005, "proof storage key count exceeds 256"));
            }
            let slots = keys.iter().map(proof_key).collect::<RpcResult<Vec<_>>>()?;
            Ok(model::proof(
                state_at(params.get(2), chain)?.proof(who, &slots)?,
            ))
        }
        "eth_getBlockReceipts" => {
            let selector = arg(params, 0)?;
            let height = if selector
                .as_str()
                .is_some_and(|s| s.starts_with("0x") && s.len() == 66)
            {
                chain
                    .block_by_hash(hash(selector)?)?
                    .map(|b| b.header.number)
            } else {
                selected_number(selector, chain)?
            };
            let Some(height) = height.filter(|n| *n <= chain.head().number) else {
                return Ok(Value::Null);
            };
            Ok(json!(model::receipts(chain, &chain.block(height)?)?))
        }
        "eth_getTransactionByBlockHashAndIndex" | "eth_getTransactionByBlockNumberAndIndex" => {
            let index = numeric(arg(params, 1)?)?;
            let block = if method == "eth_getTransactionByBlockHashAndIndex" {
                chain.block_by_hash(hash(arg(params, 0)?)?)?
            } else {
                let height = number(arg(params, 0)?, chain)?;
                if height > chain.head().number {
                    None
                } else {
                    Some(chain.block(height)?)
                }
            };
            let Some(block) = block else {
                return Ok(Value::Null);
            };
            let Ok(index) = usize::try_from(index) else {
                return Ok(Value::Null);
            };
            let Some(raw) = block.transactions.get(index) else {
                return Ok(Value::Null);
            };
            Ok(model::transaction(
                raw,
                chain.chain_id(),
                Some(&block),
                index,
            )?)
        }
        "eth_getBlockByNumber"
        | "eth_getBlockByHash"
        | "eth_getBlockTransactionCountByNumber"
        | "eth_getBlockTransactionCountByHash" => {
            let block = if method.ends_with("Hash") {
                chain.block_by_hash(hash(arg(params, 0)?)?)?
            } else {
                let n = number(arg(params, 0)?, chain)?;
                if n > chain.head().number {
                    None
                } else {
                    Some(chain.block(n)?)
                }
            };
            let Some(block) = block else {
                return Ok(Value::Null);
            };
            if method.starts_with("eth_getBlockTransaction") {
                return Ok(model::quantity(block.transactions.len() as u64));
            }
            let full = arg(params, 1)?.as_bool().ok_or_else(RpcError::params)?;
            Ok(model::block(&block, chain.chain_id(), full)?)
        }
        "eth_getTransactionByHash" | "eth_getTransactionReceipt" => {
            let id = hash(arg(params, 0)?)?;
            if let Some((block, index)) = chain.transaction_by_hash(id)? {
                if method == "eth_getTransactionReceipt" {
                    return model::receipts(chain, &block)?
                        .get(index)
                        .cloned()
                        .ok_or_else(|| RpcError::new(-32603, "receipt index missing"));
                }
                return Ok(model::transaction(
                    &block.transactions[index],
                    chain.chain_id(),
                    Some(&block),
                    index,
                )?);
            }
            if method == "eth_getTransactionByHash" {
                if let Some(tx) = pool.get(id) {
                    return Ok(model::transaction(&tx.raw, chain.chain_id(), None, 0)?);
                }
            }
            Ok(Value::Null)
        }
        "eth_getLogs" => queries::logs(chain, arg(params, 0)?),
        "qtsos_getBlockSigners" => {
            let height = number(arg(params, 0)?, chain)?;
            let block = chain.block(height)?;
            let extra =
                ExtraData::decode(&block.header.extra_data).map_err(qtsos_chain::Error::from)?;
            let digest = block.header.commit_digest()?;
            let signers = extra
                .seals
                .iter()
                .map(|seal| qtsos_protocol::shieldbft::recover_address(digest, seal))
                .collect::<qtsos_protocol::Result<Vec<_>>>()
                .map_err(qtsos_chain::Error::from)?;
            Ok(
                json!({"number":model::quantity(height),"hash":block.header.hash()?,"round":extra.round,"validators":extra.validators,"commitSigners":signers}),
            )
        }
        "qbft_getValidatorsByBlockNumber" | "qbft_getValidatorsByBlockHash" => {
            let selector = arg(params, 0)?;
            if method.ends_with("Number") && selector.as_str() == Some("pending") {
                return Ok(json!(chain.pending_validators()));
            }
            let block = if method.ends_with("Hash") {
                chain.block_by_hash(hash(selector)?)?
            } else {
                let height = number(selector, chain)?;
                if height > chain.head().number {
                    None
                } else {
                    Some(chain.block(height)?)
                }
            };
            let block = block.ok_or_else(|| RpcError::new(-32001, "block unavailable"))?;
            let extra =
                ExtraData::decode(&block.header.extra_data).map_err(qtsos_chain::Error::from)?;
            Ok(json!(extra.validators))
        }
        "qbft_proposeValidatorVote" | "qbft_discardValidatorVote" | "qbft_getPendingVotes" => {
            if method != "qbft_getPendingVotes" {
                address(arg(params, 0)?)?;
                if method == "qbft_proposeValidatorVote" {
                    arg(params, 1)?.as_bool().ok_or_else(RpcError::params)?;
                }
            }
            let engine = consensus.as_mut().ok_or_else(|| {
                RpcError::new(-32004, "active ShieldBFT validator is not configured")
            })?;
            if !engine.vote_rpc || !engine.active(chain) {
                return Err(RpcError::new(
                    -32004,
                    "local ShieldBFT vote administration is disabled or validator is inactive",
                ));
            }
            match method {
                "qbft_proposeValidatorVote" => {
                    engine.propose_vote(
                        chain,
                        address(arg(params, 0)?)?,
                        arg(params, 1)?.as_bool().ok_or_else(RpcError::params)?,
                    )?;
                    Ok(json!(true))
                }
                "qbft_discardValidatorVote" => {
                    engine.discard_vote(chain, address(arg(params, 0)?)?)?;
                    Ok(json!(true))
                }
                _ => Ok(engine.pending_votes(chain)?),
            }
        }
        "eth_feeHistory" => queries::fee_history(chain, params),
        "eth_gasPrice" => Ok(model::quantity(
            chain
                .head()
                .base_fee
                .saturating_add(U256::from(1_000_000_000u64)),
        )),
        "eth_maxPriorityFeePerGas" => Ok(model::quantity(1_000_000_000u64)),
        "eth_createAccessList" => {
            let state = state_at(params.get(1), chain)?;
            let mut value = arg(params, 0)?.clone();
            let fields = value.as_object_mut().ok_or_else(RpcError::params)?;
            let nonce = fields
                .remove("nonce")
                .as_ref()
                .map(numeric)
                .transpose()?
                .map(|n| u64::try_from(n).map_err(|_| RpcError::params()))
                .transpose()?;
            if nonce == Some(u64::MAX) {
                return Err(RpcError::params());
            }
            if let Some(kind) = fields.remove("type") {
                u8::try_from(numeric(&kind)?).map_err(|_| RpcError::params())?;
            }
            let request = call_request(&value, chain, state.header())?;
            Ok(model::access_list(
                state.create_access_list(&request, nonce)?,
            ))
        }
        "eth_call" | "eth_estimateGas" => {
            let state = state_at(params.get(1), chain)?;
            let mut request = call_request(arg(params, 0)?, chain, state.header())?;
            let result = state.call(&request)?;
            if !result.success {
                return Err(RpcError {
                    code: 3,
                    message: "execution reverted or halted".into(),
                    data: Some(model::data(&result.output)),
                });
            }
            if method == "eth_call" {
                return Ok(model::data(&result.output));
            }
            let mut low = 0;
            let mut high = request.gas;
            while high - low > 1 {
                let mid = low + (high - low) / 2;
                request.gas = mid;
                match state.call(&request) {
                    Ok(result) if result.success => high = mid,
                    _ => low = mid,
                }
            }
            Ok(model::quantity(high))
        }
        "txpool_status" => {
            pool.revalidate(chain)?;
            let status = pool.status(chain)?;
            Ok(
                json!({"pending":model::quantity(status.pending as u64),"queued":model::quantity(status.queued as u64)}),
            )
        }
        "txpool_content" => {
            pool.revalidate(chain)?;
            let mut out = json!({"pending":{},"queued":{}});
            for entry in pool.transactions() {
                let tx = &entry.transaction;
                let kind = if tx.nonce < pool.pending_nonce(chain, tx.signer)? {
                    "pending"
                } else {
                    "queued"
                };
                let sender = tx.signer.to_string().to_lowercase();
                let nonce = tx.nonce.to_string();
                if out[kind].get(&sender).is_none() {
                    out[kind][&sender] = json!({});
                }
                out[kind][&sender][&nonce] =
                    model::transaction(&entry.raw, chain.chain_id(), None, 0)?;
            }
            Ok(out)
        }
        "qtsos_stateHistory" => Ok(serde_json::to_value(chain.state_history())
            .map_err(|_| RpcError::new(-32603, "state history encoding failed"))?),
        "qtsos_rpcCapabilities" => Ok(crate::rpc_catalog::matrix()),
        "qtsos_status" => {
            pool.revalidate(chain)?;
            let net = node.network()?;
            Ok(
                json!({"chain":chain.info()?,"stateHistory":chain.state_history(),"rpcFilters":filters.status(),"pool":pool.status(chain)?,"resources":node.resources,"gossipCacheBytes":node.gossip_bytes(),"networkId":net.network_id,"enode":net.enode,
                "peers":net.peers.values().cloned().collect::<Vec<_>>(),"syncCeiling":sync_ceiling,"validatorSigning":consensus.as_ref().is_some_and(|e|e.active(chain)),
                "consensus":consensus.as_ref().map(|e|e.status(chain)).unwrap_or_else(||json!({"configured":false,"active":false})),"postQuantumImplemented":false}),
            )
        }
        "rpc_modules" => Ok(
            json!({"web3":"1.0","net":"1.0","eth":"1.0","txpool":"1.0","qbft":"1.0","qtsos":"1.0"}),
        ),
        _ => Err(RpcError::new(-32601, "method not found")),
    }
}

fn request(node: &Node, value: Value) -> Option<Value> {
    request_with(node, value, |method, params, reply| {
        execute(node, method, params, reply)
    })
}
fn request_with(
    node: &Node,
    value: Value,
    mut execute: impl FnMut(&str, &[Value], bool) -> RpcResult<Value>,
) -> Option<Value> {
    let Some(object) = value.as_object() else {
        return Some(RpcError::new(-32600, "invalid request").response(Value::Null));
    };
    let id = object.get("id").cloned();
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object.get("method").and_then(Value::as_str).is_none()
        || id
            .as_ref()
            .is_some_and(|id| !id.is_null() && !id.is_string() && !id.is_number())
    {
        return Some(RpcError::new(-32600, "invalid request").response(Value::Null));
    }
    let started = std::time::Instant::now();
    let params = object
        .get("params")
        .map(|v| v.as_array().ok_or_else(RpcError::params))
        .transpose();
    let result = match params {
        Ok(params) => {
            let method = object["method"].as_str().unwrap_or_default();
            let params = params.map(Vec::as_slice).unwrap_or_default();
            if crate::rpc_catalog::arity(method)
                .is_some_and(|(min, max)| params.len() < min || params.len() > max)
            {
                Err(RpcError::params())
            } else {
                execute(method, params, id.is_some())
            }
        }
        Err(error) => Err(error),
    };
    node.metrics.rpc.record(started, result.is_ok());
    id.map(|id| match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(error) => error.response(id),
    })
}
fn process(node: &Node, body: &[u8]) -> Option<Value> {
    let value: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return Some(RpcError::new(-32700, "parse error").response(Value::Null)),
    };
    if let Value::Array(values) = value {
        if values.is_empty() || values.len() > MAX_BATCH {
            return Some(RpcError::new(-32600, "invalid or oversized batch").response(Value::Null));
        }
        let responses = values
            .into_iter()
            .filter_map(|value| request(node, value))
            .collect::<Vec<_>>();
        if responses.is_empty() {
            None
        } else {
            Some(Value::Array(responses))
        }
    } else {
        request(node, value)
    }
}
fn cors(
    headers: &HeaderMap,
    origins: &[String],
) -> std::result::Result<Option<HeaderValue>, StatusCode> {
    let Some(origin) = headers.get("origin") else {
        return Ok(None);
    };
    let value = origin.to_str().map_err(|_| StatusCode::FORBIDDEN)?;
    if origins
        .iter()
        .any(|allowed| allowed == "*" || allowed == value)
    {
        Ok(Some(origin.clone()))
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}
async fn options(State(state): State<HttpState>, headers: HeaderMap) -> Response {
    let origin = match cors(&headers, &state.origins) {
        Ok(origin) => origin,
        Err(code) => return code.into_response(),
    };
    response(StatusCode::NO_CONTENT, None, origin)
}
fn response(code: StatusCode, body: Option<Vec<u8>>, origin: Option<HeaderValue>) -> Response {
    let mut response = (code, body.unwrap_or_default()).into_response();
    response
        .headers_mut()
        .insert("content-type", HeaderValue::from_static("application/json"));
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert("access-control-allow-origin", origin);
        response.headers_mut().insert(
            "access-control-allow-methods",
            HeaderValue::from_static("POST, OPTIONS"),
        );
        response.headers_mut().insert(
            "access-control-allow-headers",
            HeaderValue::from_static("content-type"),
        );
        response
            .headers_mut()
            .insert("vary", HeaderValue::from_static("Origin"));
    }
    response
}
async fn handle(
    State(state): State<HttpState>,
    headers: HeaderMap,
    Extension(permit): Extension<Arc<IngressPermit>>,
    body: Bytes,
) -> Response {
    let origin = match cors(&headers, &state.origins) {
        Ok(origin) => origin,
        Err(code) => return code.into_response(),
    };
    if !headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|v| v.trim() == "application/json")
        })
    {
        return response(StatusCode::UNSUPPORTED_MEDIA_TYPE, None, origin);
    }
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        blocking(state.node, move |node| {
            let _permit = permit;
            Ok(process(node, &body))
        }),
    )
    .await;
    match result {
        Ok(Ok(Some(value))) => match serde_json::to_vec(&value) {
            Ok(bytes) if bytes.len() <= 16 * 1024 * 1024 => {
                response(StatusCode::OK, Some(bytes), origin)
            }
            _ => response(
                StatusCode::OK,
                Some(
                    RpcError::new(-32005, "RPC response limit exceeded")
                        .response(Value::Null)
                        .to_string()
                        .into_bytes(),
                ),
                origin,
            ),
        },
        Ok(Ok(None)) => response(StatusCode::NO_CONTENT, None, origin),
        _ => response(StatusCode::SERVICE_UNAVAILABLE, None, origin),
    }
}
async fn ingress(State(state): State<IngressState>, mut request: Request, next: Next) -> Response {
    let permit = match state.slots.try_acquire_owned() {
        Ok(permit) => Arc::new(IngressPermit {
            _slot: permit,
            _usage: if state.rpc {
                Some(state.metrics.rpc_slots.enter())
            } else {
                None
            },
        }),
        Err(_) => {
            state
                .metrics
                .http_rejected
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
    };
    request.extensions_mut().insert(permit);
    tokio::time::timeout(Duration::from_secs(15), next.run(request))
        .await
        .unwrap_or_else(|_| StatusCode::REQUEST_TIMEOUT.into_response())
}
async fn live(State(state): State<HttpState>, headers: HeaderMap) -> Response {
    let origin = match cors(&headers, &state.origins) {
        Ok(value) => value,
        Err(code) => return code.into_response(),
    };
    let live = state.node.metrics.live();
    let mut out = response(
        if live {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Some(json!({"live":live}).to_string().into_bytes()),
        origin,
    );
    out.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    out
}
async fn diagnostics(
    State(state): State<HttpState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Extension(permit): Extension<Arc<IngressPermit>>,
) -> Response {
    let origin = match cors(&headers, &state.origins) {
        Ok(value) => value,
        Err(code) => return code.into_response(),
    };
    let metrics = uri.path() == "/metrics";
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        blocking(state.node, move |node| {
            let _permit = permit;
            let health = crate::diagnostics::health(node);
            let body = if metrics {
                crate::diagnostics::prometheus(node, &health).into_bytes()
            } else {
                serde_json::to_vec(&health)?
            };
            Ok((health["ready"] == true, body))
        }),
    )
    .await;
    let mut out = match result {
        Ok(Ok((ready, body))) => response(
            if metrics || ready {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            Some(body),
            origin,
        ),
        _ => response(
            StatusCode::SERVICE_UNAVAILABLE,
            Some(
                json!({"ready":false,"reason":"diagnostics_busy"})
                    .to_string()
                    .into_bytes(),
            ),
            origin,
        ),
    };
    if metrics {
        out.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        );
    }
    out.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    out
}
pub(crate) async fn serve(
    listener: TcpListener,
    node: Arc<Node>,
    origins: Vec<String>,
    websocket: websocket::WebSocketConfig,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(crate::diagnostics::RPC_CAPACITY));
    let metrics = node.metrics.clone();
    let websocket = websocket::Shared::new(websocket, slots.clone(), stop.clone(), metrics.clone());
    let connections = websocket.connections.clone();
    let max_connections = websocket.config.max_connections as u32;
    let max_request_bytes = node.resources.rpc_request_bytes();
    let state = HttpState {
        node,
        origins: Arc::new(origins),
        websocket,
    };
    let rpc = Router::new()
        .route("/", post(handle).options(options).get(websocket::upgrade))
        .route("/ws", axum::routing::get(websocket::upgrade))
        .layer(DefaultBodyLimit::max(max_request_bytes))
        .layer(middleware::from_fn_with_state(
            IngressState {
                slots,
                metrics: metrics.clone(),
                rpc: true,
            },
            ingress,
        ));
    let probes = Router::new()
        .route("/health", axum::routing::get(diagnostics))
        .route("/health/ready", axum::routing::get(diagnostics))
        .route("/metrics", axum::routing::get(diagnostics))
        .layer(middleware::from_fn_with_state(
            IngressState {
                slots: Arc::new(Semaphore::new(2)),
                metrics,
                rpc: false,
            },
            ingress,
        ));
    let app = rpc
        .merge(probes)
        .route("/health/live", axum::routing::get(live))
        .with_state(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*stop.borrow() {
                if stop.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .map_err(|e| error(format!("HTTP service: {e}")))?;
    // Upgraded sessions are detached by Axum; await them before releasing the DB.
    let _drained = connections.acquire_many_owned(max_connections).await?;
    Ok(())
}
