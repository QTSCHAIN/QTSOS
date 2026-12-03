//! Connection-scoped Ethereum subscriptions. Consensus never waits for a socket.
use super::{cors, execute, request_with, HttpState, RpcError, RpcResult, MAX_BATCH};
use crate::{
    error,
    service::{blocking, Node, RpcEventKind},
    Result,
};
use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

/// Limits are per RPC listener; outbound bytes include the in-flight write.
#[derive(Clone, Debug)]
pub struct WebSocketConfig {
    pub max_connections: usize,
    pub max_subscriptions_per_connection: usize,
    pub max_subscriptions: usize,
    pub outbound_messages: usize,
    pub outbound_bytes: usize,
    pub send_timeout: Duration,
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
}
impl Default for WebSocketConfig {
    fn default() -> Self {
        Self {
            max_connections: 32,
            max_subscriptions_per_connection: 64,
            max_subscriptions: 1024,
            outbound_messages: 128,
            outbound_bytes: 4 * 1024 * 1024,
            send_timeout: Duration::from_secs(5),
            ping_interval: Duration::from_secs(15),
            pong_timeout: Duration::from_secs(30),
        }
    }
}
impl WebSocketConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=256).contains(&self.max_connections)
            || !(1..=256).contains(&self.max_subscriptions_per_connection)
            || !(1..=65536).contains(&self.max_subscriptions)
            || !(1..=4096).contains(&self.outbound_messages)
            || !(1024..=64 * 1024 * 1024).contains(&self.outbound_bytes)
            || [self.send_timeout, self.ping_interval, self.pong_timeout]
                .iter()
                .any(|d| d.is_zero() || *d > Duration::from_secs(3600))
        {
            return Err(error("invalid WebSocket resource limits"));
        }
        Ok(())
    }
}
#[derive(Clone)]
pub(super) struct Shared {
    pub config: Arc<WebSocketConfig>,
    pub connections: Arc<Semaphore>,
    subscriptions: Arc<Semaphore>,
    jobs: Arc<Semaphore>,
    stop: watch::Receiver<bool>,
    metrics: Arc<crate::diagnostics::Metrics>,
}
impl Shared {
    pub(super) fn new(
        config: WebSocketConfig,
        jobs: Arc<Semaphore>,
        stop: watch::Receiver<bool>,
        metrics: Arc<crate::diagnostics::Metrics>,
    ) -> Self {
        Self {
            connections: Arc::new(Semaphore::new(config.max_connections)),
            subscriptions: Arc::new(Semaphore::new(config.max_subscriptions)),
            config: Arc::new(config),
            jobs,
            stop,
            metrics,
        }
    }
}
pub(super) async fn upgrade(
    State(state): State<HttpState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(code) = cors(&headers, &state.origins) {
        return code.into_response();
    }
    if *state.websocket.stop.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Ok(permit) = state.websocket.connections.clone().try_acquire_owned() else {
        state
            .websocket
            .metrics
            .ws_rejected
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let max_request = state.node.resources.rpc_request_bytes();
    ws.max_message_size(max_request)
        .max_frame_size(max_request)
        .write_buffer_size(0)
        .max_write_buffer_size(state.websocket.config.outbound_bytes + max_request)
        .on_upgrade(move |socket| connection(socket, state.node, state.websocket, permit))
}
struct Subscription {
    since: u128,
    kind: Kind,
    _permit: OwnedSemaphorePermit,
    _metric: crate::diagnostics::GaugeGuard,
}
#[derive(Clone)]
enum Kind {
    Pending,
    Heads,
    Logs(Arc<super::queries::LogFilter>),
}
struct Session {
    shared: Shared,
    subscriptions: BTreeMap<String, Subscription>,
}
impl Session {
    fn execute(
        &mut self,
        node: &Node,
        method: &str,
        params: &[Value],
        reply: bool,
    ) -> RpcResult<Value> {
        match method {
            "eth_subscribe" => {
                let kind = match params.first().and_then(Value::as_str) {
                    Some("newPendingTransactions") if params.len() == 1 => Kind::Pending,
                    Some("newHeads") if params.len() == 1 => Kind::Heads,
                    Some("logs") if params.len() == 1 || params.len() == 2 => {
                        let empty = json!({});
                        let filter = params.get(1).unwrap_or(&empty);
                        let fields = filter.as_object().ok_or_else(RpcError::params)?;
                        if fields.keys().any(|key| key != "address" && key != "topics") {
                            return Err(RpcError::params());
                        }
                        Kind::Logs(Arc::new(super::queries::LogFilter::parse(filter)?))
                    }
                    _ => return Err(RpcError::params()),
                };
                // A notification cannot receive its subscription ID; never allocate it.
                if !reply {
                    return Ok(Value::Null);
                }
                if self.subscriptions.len() >= self.shared.config.max_subscriptions_per_connection {
                    return Err(RpcError::new(
                        -32005,
                        "connection subscription limit exceeded",
                    ));
                }
                let permit = self
                    .shared
                    .subscriptions
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| RpcError::new(-32005, "server subscription limit exceeded"))?;
                let since = node.state()?.rpc_sequence;
                let id = loop {
                    let id = format!("0x{}", hex::encode(rand::random::<[u8; 16]>()));
                    if !self.subscriptions.contains_key(&id) {
                        break id;
                    }
                };
                self.subscriptions.insert(
                    id.clone(),
                    Subscription {
                        since,
                        kind,
                        _permit: permit,
                        _metric: self.shared.metrics.ws_subscriptions.enter(),
                    },
                );
                Ok(json!(id))
            }
            "eth_unsubscribe" => {
                if params.len() != 1 {
                    return Err(RpcError::params());
                }
                let id = super::string(&params[0])?;
                Ok(json!(self.subscriptions.remove(id).is_some()))
            }
            _ => execute(node, method, params, reply),
        }
    }
    fn process(&mut self, node: &Node, body: &str) -> Option<Value> {
        let value: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Some(RpcError::new(-32700, "parse error").response(Value::Null)),
        };
        if let Value::Array(values) = value {
            if values.is_empty() || values.len() > MAX_BATCH {
                return Some(
                    RpcError::new(-32600, "invalid or oversized batch").response(Value::Null),
                );
            }
            let responses: Vec<_> = values
                .into_iter()
                .filter_map(|v| {
                    request_with(node, v, |method, params, reply| {
                        self.execute(node, method, params, reply)
                    })
                })
                .collect();
            if responses.is_empty() {
                None
            } else {
                Some(json!(responses))
            }
        } else {
            request_with(node, value, |method, params, reply| {
                self.execute(node, method, params, reply)
            })
        }
    }
}
struct Outbound {
    message: Message,
    _bytes: OwnedSemaphorePermit,
}
struct Output {
    queue: mpsc::Sender<Outbound>,
    bytes: Arc<Semaphore>,
    limit: usize,
    timeout: Duration,
    stop: watch::Receiver<bool>,
}
impl Output {
    async fn send(&self, message: Message) -> Result<()> {
        let mut stop = self.stop.clone();
        if *stop.borrow() {
            return Err(error("node stopping"));
        }
        let size = match &message {
            Message::Text(text) => text.len(),
            Message::Binary(data) | Message::Ping(data) | Message::Pong(data) => data.len(),
            Message::Close(frame) => frame.as_ref().map_or(0, |f| f.reason.len() + 2),
        }
        .max(1);
        if size > self.limit {
            return Err(error("WebSocket outbound byte limit exceeded"));
        }
        let sending = tokio::time::timeout(self.timeout, async {
            let permit = self.bytes.clone().acquire_many_owned(size as u32).await?;
            self.queue
                .send(Outbound {
                    message,
                    _bytes: permit,
                })
                .await
                .map_err(|_| error("WebSocket writer stopped"))
        });
        tokio::select! {
            _ = stop.changed() => return Err(error("node stopping")),
            result = sending => result.map_err(|_| error("WebSocket outbound queue timeout"))??,
        }
        Ok(())
    }
    async fn json(&self, value: &Value) -> Result<()> {
        let mut buffer = LimitedBuffer {
            bytes: Vec::new(),
            limit: self.limit,
        };
        serde_json::to_writer(&mut buffer, value)?;
        self.send(Message::Text(String::from_utf8(buffer.bytes)?.into()))
            .await
    }
}
struct LimitedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}
impl std::io::Write for LimitedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other(
                "WebSocket outbound byte limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
async fn job<T: Send + 'static>(
    shared: &Shared,
    node: Arc<Node>,
    action: impl FnOnce(&Node) -> Result<T> + Send + 'static,
) -> Result<T> {
    let permit = shared
        .jobs
        .clone()
        .try_acquire_owned()
        .map_err(|_| error("RPC workers busy"))?;
    let usage = shared.metrics.rpc_slots.enter();
    tokio::time::timeout(
        Duration::from_secs(15),
        blocking(node, move |node| {
            let _permit = permit;
            let _usage = usage;
            action(node)
        }),
    )
    .await
    .map_err(|_| error("WebSocket RPC operation timeout"))?
}
async fn connection(
    socket: WebSocket,
    node: Arc<Node>,
    shared: Shared,
    _permit: OwnedSemaphorePermit,
) {
    let _connection_metric = shared.metrics.ws_connections.enter();
    let mut stop = shared.stop.clone();
    let mut events = node.rpc_events.subscribe();
    let (mut sink, mut input) = socket.split();
    let (queue, mut output_rx) = mpsc::channel::<Outbound>(shared.config.outbound_messages);
    let output = Output {
        queue,
        bytes: Arc::new(Semaphore::new(shared.config.outbound_bytes)),
        limit: shared.config.outbound_bytes,
        timeout: shared.config.send_timeout,
        stop: shared.stop.clone(),
    };
    let (close_tx, mut close_rx) = watch::channel::<Option<CloseFrame>>(None);
    let send_timeout = shared.config.send_timeout;
    let mut writer = tokio::spawn(async move {
        loop {
            tokio::select! { biased;
                _ = close_rx.changed() => {
                    let frame = close_rx.borrow().clone();
                    let _ = tokio::time::timeout(Duration::from_millis(250), sink.send(Message::Close(frame))).await;
                    break;
                }
                next = output_rx.recv() => {
                    let Some(outbound) = next else { break; };
                    if !matches!(tokio::time::timeout(send_timeout, sink.send(outbound.message)).await, Ok(Ok(()))) { break; }
                    // Keep the byte permit through the entire write/flush.
                    drop(outbound._bytes);
                }
            }
        }
    });
    let mut session = Session {
        shared: shared.clone(),
        subscriptions: BTreeMap::new(),
    };
    let mut heartbeat = tokio::time::interval_at(
        Instant::now() + shared.config.ping_interval,
        shared.config.ping_interval,
    );
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ping: Option<(Vec<u8>, Instant)> = None;
    let outcome: Result<()> = async {
        while !*stop.borrow() {
            tokio::select! { biased;
                _ = stop.changed() => return Ok(()),
                _ = &mut writer => return Err(error("WebSocket write failed or timed out")),
                _ = async {
                    if let Some((_, deadline)) = &ping { tokio::time::sleep_until(*deadline).await; }
                    else { std::future::pending::<()>().await; }
                } => return Err(error("WebSocket pong timeout")),
                _ = heartbeat.tick() => {
                    if ping.is_none() {
                        let payload = rand::random::<[u8; 8]>().to_vec();
                        output.send(Message::Ping(payload.clone().into())).await?;
                        ping = Some((payload, Instant::now() + shared.config.pong_timeout));
                    }
                }
                incoming = input.next() => match incoming {
                    Some(Ok(Message::Text(body))) => {
                        let (next, response) = tokio::select! {
                            _ = stop.changed() => return Ok(()),
                            _ = &mut writer => return Err(error("WebSocket writer stopped")),
                            result = job(&shared, node.clone(), move |node| {
                                let response = session.process(node, &body);
                                Ok((session, response))
                            }) => result?,
                        };
                        session = next;
                        if let Some(value) = response { output.json(&value).await?; }
                    }
                    Some(Ok(Message::Pong(payload))) => {
                        if ping.as_ref().is_some_and(|(expected, _)| expected.as_slice() == payload.as_ref()) { ping = None; }
                    }
                    Some(Ok(Message::Ping(payload))) => output.send(Message::Pong(payload)).await?,
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(Message::Binary(_))) => return Err(error("WebSocket JSON-RPC requires text messages")),
                    Some(Err(err)) => return Err(err.into()),
                },
                event = events.recv() => {
                    let event = event.map_err(|_| error("WebSocket event backlog exceeded; reconnect and recover via RPC"))?;
                    let eligible = session.subscriptions.iter().filter(|(_, sub)| event.sequence > sub.since).collect::<Vec<_>>();
                    match event.kind {
                        RpcEventKind::Pending(hash) => for (id, sub) in eligible {
                            if matches!(sub.kind, Kind::Pending) { notify(&output, id, &json!(hash)).await?; }
                        },
                        RpcEventKind::Block {hash, number} => {
                            let heads = eligible.iter().any(|(_, sub)| matches!(sub.kind, Kind::Heads));
                            let logs = eligible.iter().any(|(_, sub)| matches!(sub.kind, Kind::Logs(_)));
                            if !heads && !logs { continue; }
                            let (header, entries) = tokio::select! {
                                _ = stop.changed() => return Ok(()),
                                _ = &mut writer => return Err(error("WebSocket writer stopped")),
                                result = job(&shared, node.clone(), move |node| {
                                    let state = node.state()?;
                                    let block = state.chain.block(number)?;
                                    if block.header.hash()? != hash { return Err(error("subscription block mismatch")); }
                                    Ok((if heads { crate::rpc_types::header(&block.header)? } else { Value::Null },
                                        if logs { crate::rpc_types::subscription_logs(&state.chain, &block)? } else { Vec::new() }))
                                }) => result?,
                            };
                            for (id, sub) in eligible {
                                match &sub.kind {
                                    Kind::Heads => notify(&output, id, &header).await?,
                                    Kind::Logs(filter) => for log in &entries {
                                        if filter.matches(log).map_err(|e| error(e.message))? { notify(&output, id, log).await?; }
                                    },
                                    Kind::Pending => {},
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }.await;
    let outcome = if *shared.stop.borrow() {
        Ok(())
    } else {
        outcome
    };
    if let Err(error) = &outcome {
        shared
            .metrics
            .ws_errors
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        eprintln!("QTSOS WebSocket disconnected: {error}");
    }
    let frame = CloseFrame {
        code: if outcome.is_ok() { 1001 } else { 1013 },
        reason: if outcome.is_ok() {
            "connection closed"
        } else {
            "subscription unavailable; reconnect and recover via RPC"
        }
        .into(),
    };
    let _ = close_tx.send(Some(frame));
    // A JoinHandle already completed in select must not be polled twice.
    if !writer.is_finished()
        && tokio::time::timeout(Duration::from_millis(300), &mut writer)
            .await
            .is_err()
    {
        writer.abort();
        let _ = writer.await;
    }
}
async fn notify(output: &Output, id: &str, value: &Value) -> Result<()> {
    output.json(&json!({"jsonrpc":"2.0","method":"eth_subscription", "params":{"subscription":id,"result":value}})).await
}
