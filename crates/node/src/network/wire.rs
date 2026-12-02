use crate::{error, resources::ResourceLimits, Result};
use alloy_primitives::{bytes::Bytes, B512};
use futures::{stream::SplitSink, SinkExt, StreamExt};
use qtsos_protocol::{safe_rlp as r, B256, U256};
use qtsos_rlpx::stream::ECIESStream;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::{mpsc, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};

pub(super) const ETH: u8 = 0x10;
pub(super) const ISTANBUL: u8 = ETH + 0x11;
pub(super) const MAX_PACKET: usize = crate::resources::RLPX_FRAME_MAX;
struct Incoming {
    code: u8,
    payload: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}
pub(super) struct Wire {
    stream: Option<ECIESStream<TcpStream>>,
    writer: Option<SplitSink<ECIESStream<TcpStream>, Bytes>>,
    incoming: Option<mpsc::Receiver<Result<Incoming>>>,
    read_task: Option<JoinHandle<()>>,
    incoming_permit: Option<OwnedSemaphorePermit>,
    compressed: bool,
    pub qbft: bool,
    limits: ResourceLimits,
    outbound: Arc<Semaphore>,
    metrics: Option<Arc<crate::diagnostics::Metrics>>,
    id: B512,
}
impl Drop for Wire {
    fn drop(&mut self) {
        if let Some(task) = self.read_task.take() {
            task.abort();
        }
    }
}
impl Wire {
    pub fn new(stream: ECIESStream<TcpStream>) -> Self {
        let id = stream.remote_id();
        Self {
            stream: Some(stream),
            writer: None,
            incoming: None,
            read_task: None,
            incoming_permit: None,
            compressed: false,
            qbft: false,
            limits: ResourceLimits::default(),
            outbound: Arc::new(Semaphore::new(4)),
            metrics: None,
            id,
        }
    }
    pub fn configure(&mut self, node: &crate::service::Node) -> Result<()> {
        self.limits = node.resources.clone();
        self.outbound = node.p2p_outbound.clone();
        self.metrics = Some(node.metrics.clone());
        if let Some(stream) = &mut self.stream {
            stream.set_frame_limit(
                (snap::raw::max_compress_len(self.limits.p2p_message_bytes) + 1).min(MAX_PACKET),
            )?;
        }
        Ok(())
    }
    pub fn remote_id(&self) -> B512 {
        self.id
    }
    pub async fn send(&mut self, code: u8, payload: Vec<u8>) -> Result<()> {
        self.send_slice(code, &payload).await
    }
    pub async fn send_slice(&mut self, code: u8, payload: &[u8]) -> Result<()> {
        if payload.len() > self.limits.p2p_message_bytes {
            self.count(|m| &m.p2p_oversize);
            return Err(error("P2P payload exceeds configured resource budget"));
        }
        let _permit = tokio::time::timeout(
            self.limits.queue_timeout(),
            self.outbound.clone().acquire_owned(),
        )
        .await
        .map_err(|_| {
            self.count(|m| &m.p2p_queue_drops);
            error("P2P outbound work queue timeout")
        })??;
        let mut packet = r::number(u64::from(code));
        if self.compressed {
            packet.extend(snap::raw::Encoder::new().compress_vec(payload)?);
        } else {
            packet.extend(payload);
        }
        if packet.len() > MAX_PACKET {
            self.count(|m| &m.p2p_oversize);
            return Err(error("P2P compressed payload exceeds 24-bit RLPx frame"));
        }
        let timeout = Duration::from_secs(self.limits.p2p_write_timeout_seconds);
        let write = async {
            if let Some(writer) = &mut self.writer {
                writer.send(Bytes::from(packet)).await
            } else {
                self.stream
                    .as_mut()
                    .ok_or_else(|| std::io::Error::other("P2P writer missing"))?
                    .send(Bytes::from(packet))
                    .await
            }
        };
        tokio::time::timeout(timeout, write).await.map_err(|_| {
            self.count(|m| &m.p2p_write_timeouts);
            error("P2P write timeout")
        })??;
        Ok(())
    }
    fn count(&self, f: impl FnOnce(&crate::diagnostics::Metrics) -> &AtomicU64) {
        if let Some(m) = &self.metrics {
            f(m).fetch_add(1, Ordering::Relaxed);
        }
    }
    pub async fn receive(&mut self) -> Result<(u8, Vec<u8>)> {
        self.incoming_permit.take();
        if let Some(incoming) = &mut self.incoming {
            let received = incoming
                .recv()
                .await
                .ok_or_else(|| error("P2P reader stopped"))??;
            self.incoming_permit = Some(received._permit);
            return Ok((received.code, received.payload));
        }
        let packet = self
            .stream
            .as_mut()
            .ok_or_else(|| error("P2P reader missing"))?
            .next()
            .await
            .ok_or_else(|| error("P2P stream closed"))??;
        decode_packet_limit(&packet, self.compressed, self.limits.p2p_message_bytes)
    }
    /// One bounded reader per authenticated peer. Its frame deadline survives session select!
    /// cancellation, and a stalled writer no longer prevents reads/queue enforcement.
    pub fn start_reader(&mut self, node: Arc<crate::service::Node>) -> Result<()> {
        let (writer, mut reader) = self
            .stream
            .take()
            .ok_or_else(|| error("P2P reader already started"))?
            .split();
        self.writer = Some(writer);
        let (tx, rx) = mpsc::channel(1);
        self.incoming = Some(rx);
        let limits = self.limits.clone();
        let compressed = self.compressed;
        let inbound = node.p2p_inbound.clone();
        let metrics = node.metrics.clone();
        self.read_task = Some(tokio::spawn(async move {
            let mut tokens = (limits.p2p_message_bytes * 4) as f64;
            let mut last = Instant::now();
            loop {
                let result: Result<Incoming> = async {
                    let packet = tokio::time::timeout(
                        Duration::from_secs(limits.p2p_read_timeout_seconds),
                        reader.next(),
                    )
                    .await
                    .map_err(|_| {
                        metrics.p2p_read_timeouts.fetch_add(1, Ordering::Relaxed);
                        error("P2P frame read deadline exceeded")
                    })?
                    .ok_or_else(|| error("P2P stream closed"))??;
                    let permit = tokio::time::timeout(
                        limits.queue_timeout(),
                        inbound.clone().acquire_owned(),
                    )
                    .await
                    .map_err(|_| {
                        metrics.p2p_queue_drops.fetch_add(1, Ordering::Relaxed);
                        error("P2P inbound work queue timeout")
                    })??;
                    let (code, payload) =
                        decode_packet_limit(&packet, compressed, limits.p2p_message_bytes)
                            .inspect_err(|_| {
                                let claimed = packet.get(1..).and_then(|p| {
                                    if compressed {
                                        snap::raw::decompress_len(p).ok()
                                    } else {
                                        Some(p.len())
                                    }
                                });
                                if packet.len() > MAX_PACKET
                                    || claimed.is_some_and(|n| n > limits.p2p_message_bytes)
                                {
                                    metrics.p2p_oversize.fetch_add(1, Ordering::Relaxed);
                                }
                            })?;
                    tokens = (tokens
                        + last.elapsed().as_secs_f64()
                            * (limits.p2p_rate_mib_per_second * 1024 * 1024) as f64)
                        .min((limits.p2p_message_bytes * 4) as f64);
                    last = Instant::now();
                    if payload.len() as f64 > tokens {
                        metrics.p2p_rate_limited.fetch_add(1, Ordering::Relaxed);
                        return Err(error("P2P decompressed byte rate exceeded"));
                    }
                    tokens -= payload.len() as f64;
                    Ok(Incoming {
                        code,
                        payload,
                        _permit: permit,
                    })
                }
                .await;
                let failed = result.is_err();
                if !matches!(
                    tokio::time::timeout(limits.queue_timeout(), tx.send(result)).await,
                    Ok(Ok(()))
                ) {
                    metrics.p2p_queue_drops.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                if failed {
                    break;
                }
            }
        }));
        Ok(())
    }
    pub async fn hello(&mut self, id: B512, port: u16) -> Result<String> {
        self.hello_qbft(id, port, false).await
    }
    pub async fn hello_qbft(&mut self, id: B512, port: u16, enabled: bool) -> Result<String> {
        let mut capabilities = vec![r::list(&[r::bytes(b"eth"), r::number(68)])];
        if enabled {
            capabilities.push(r::list(&[r::bytes(b"istanbul"), r::number(100)]));
        }
        self.send(
            0,
            r::list(&[
                r::number(5),
                r::bytes(concat!("QTSOS/v", env!("CARGO_PKG_VERSION")).as_bytes()),
                r::list(&capabilities),
                r::number(u64::from(port)),
                r::bytes(id.as_slice()),
            ]),
        )
        .await?;
        let (code, payload) = tokio::time::timeout(Duration::from_secs(10), self.receive())
            .await
            .map_err(|_| error("Hello timeout"))??;
        let client = parse_hello(&payload, code, self.remote_id(), id)?;
        if enabled {
            let root = r::decode(&payload)?;
            for cap in root.list()?[2].list()? {
                let c = cap.list()?;
                if c[0].bytes()? == b"istanbul" && c[1].u64()? == 100 {
                    self.qbft = true;
                }
            }
        }
        self.compressed = true;
        Ok(client)
    }
}
fn decode_packet_limit(packet: &[u8], compressed: bool, limit: usize) -> Result<(u8, Vec<u8>)> {
    if packet.len() > MAX_PACKET {
        return Err(error("P2P packet limit exceeded"));
    }
    // The supported p2p+eth/68 message ids fit in one canonical RLP byte.
    let first = *packet.first().ok_or_else(|| error("empty P2P message"))?;
    let code = if first == 0x80 {
        0
    } else if first > 0 && first < 0x80 {
        first
    } else {
        return Err(error("noncanonical/unsupported message id"));
    };
    let payload = &packet[1..];
    if compressed {
        if snap::raw::decompress_len(payload)? > limit {
            return Err(error("Snappy decompression limit exceeded"));
        }
        Ok((code, snap::raw::Decoder::new().decompress_vec(payload)?))
    } else {
        if payload.len() > limit {
            return Err(error("P2P uncompressed payload budget exceeded"));
        }
        Ok((code, payload.to_vec()))
    }
}
#[cfg(test)]
fn decode_packet(packet: &[u8], compressed: bool) -> Result<(u8, Vec<u8>)> {
    decode_packet_limit(packet, compressed, crate::resources::P2P_PAYLOAD_MAX)
}
fn parse_hello(payload: &[u8], code: u8, remote_id: B512, local_id: B512) -> Result<String> {
    if code != 0 {
        return Err(error(format!("peer did not send Hello (message {code})")));
    }
    let root = r::decode(payload)?;
    let fields = root.list()?;
    if fields.len() < 5
        || fields[0].u64()? < 5
        || fields[1].bytes()?.len() > 256
        || fields[2].list()?.len() > 64
    {
        return Err(error("unsupported or malformed Hello"));
    }
    if fields[4].bytes()? != remote_id.as_slice() || remote_id == local_id {
        return Err(error("Hello identity mismatch/self connection"));
    }
    let mut matched = false;
    for entry in fields[2].list()? {
        let f = entry.list()?;
        if f.len() != 2 {
            return Err(error("malformed capability"));
        }
        if f[0].bytes()? == b"eth" && f[1].u64()? == 68 {
            matched = true;
        }
    }
    if !matched {
        return Err(error("peer does not support eth/68"));
    }
    let client = String::from_utf8_lossy(fields[1].bytes()?).into_owned();
    Ok(client)
}

#[derive(Clone)]
pub(super) struct Status {
    pub network_id: u64,
    pub head: B256,
    pub genesis: B256,
    pub fork: [u8; 4],
    pub height: u64,
}
impl Status {
    pub fn encode(&self) -> Vec<u8> {
        r::list(&[
            r::number(68),
            r::number(self.network_id),
            r::uint(U256::from(self.height) + U256::from(1)),
            r::bytes(self.head.as_slice()),
            r::bytes(self.genesis.as_slice()),
            r::list(&[r::bytes(&self.fork), r::number(0)]),
        ])
    }
    pub fn decode(payload: &[u8], expected: &Status) -> Result<Self> {
        let root = r::decode(payload)?;
        let f = root.list()?;
        if f.len() != 6 {
            return Err(error("eth/68 Status requires six fields"));
        }
        if f[0].u64()? != 68
            || f[1].u64()? != expected.network_id
            || f[4].bytes()? != expected.genesis.as_slice()
        {
            return Err(error(format!("eth Status mismatch: peer version={}, network={}, genesis=0x{}; expected network={}, genesis={}",
                f[0].u64()?,f[1].u64()?,hex::encode(f[4].bytes()?),expected.network_id,expected.genesis)));
        }
        f[2].uint()?;
        let fork = f[5].list()?;
        if fork.len() != 2 || fork[0].bytes()? != expected.fork || fork[1].u64()? != 0 {
            return Err(error(
                "eth fork ID incompatible with London-at-genesis profile",
            ));
        }
        Ok(Self {
            network_id: expected.network_id,
            head: qtsos_protocol::block::fixed::<32>(&f[3])?.into(),
            genesis: expected.genesis,
            fork: expected.fork,
            height: 0,
        })
    }
}
pub(super) fn envelope(payload: &[u8]) -> Result<(u64, Vec<u8>)> {
    let root = r::decode(payload)?;
    let fields = root.list()?;
    if fields.len() != 2 {
        return Err(error("request/response envelope must have two fields"));
    }
    Ok((fields[0].u64()?, fields[1].raw.to_vec()))
}
pub(super) fn request(id: u64, body: Vec<u8>) -> Vec<u8> {
    r::list(&[r::number(id), body])
}
pub(super) fn transaction_list(raw: &[u8]) -> Result<Vec<Vec<u8>>> {
    let root = r::decode(raw)?;
    let fields = root.list()?;
    if fields.len() > 4096 {
        return Err(error("transaction packet item limit"));
    }
    fields
        .iter()
        .map(|field| {
            Ok(if field.is_list() {
                field.raw.to_vec()
            } else {
                field.bytes()?.to_vec()
            })
        })
        .collect()
}
pub(super) fn encoded_transaction(raw: &[u8]) -> Vec<u8> {
    if matches!(raw.first(), Some(1 | 2)) {
        r::bytes(raw)
    } else {
        raw.to_vec()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn frame_ids_and_snappy_length_limits_are_checked_before_allocation() {
        for invalid in [vec![], vec![0], vec![0x81, 0x10]] {
            assert!(decode_packet(&invalid, false).is_err());
        }
        assert!(decode_packet(&[0x10, 0x80, 0x80, 0x80, 0x10], true)
            .unwrap_err()
            .to_string()
            .contains("limit"));
        let mut packet = vec![0x10];
        packet.extend(
            snap::raw::Encoder::new()
                .compress_vec(&r::list(&[]))
                .unwrap(),
        );
        assert_eq!(decode_packet(&packet, true).unwrap(), (0x10, r::list(&[])));
        assert!(envelope(&r::list(&[])).is_err());
        assert!(envelope(&r::list(&[r::number(0), r::list(&[]), r::number(0)])).is_err());
    }
    #[test]
    fn status_pins_network_genesis_and_fork_and_hello_pins_peer_identity() {
        let expected = Status {
            network_id: 88868,
            head: B256::repeat_byte(1),
            genesis: B256::repeat_byte(2),
            fork: [1, 2, 3, 4],
            height: 10,
        };
        assert!(Status::decode(&expected.encode(), &expected).is_ok());
        let raw = expected.encode();
        let root = r::decode(&raw).unwrap();
        let fields = root.list().unwrap();
        for (index, value) in [
            (1, r::number(99)),
            (4, r::bytes(&[3; 32])),
            (5, r::list(&[r::bytes(&[4; 4]), r::number(0)])),
        ] {
            let mut changed = fields.iter().map(|v| v.raw.to_vec()).collect::<Vec<_>>();
            changed[index] = value;
            assert!(Status::decode(&r::list(&changed), &expected).is_err());
        }
        let remote = B512::repeat_byte(1);
        let local = B512::repeat_byte(2);
        let hello = r::list(&[
            r::number(5),
            r::bytes(b"test"),
            r::list(&[r::list(&[r::bytes(b"eth"), r::number(68)])]),
            r::number(0),
            r::bytes(remote.as_slice()),
        ]);
        assert!(parse_hello(&hello, 0, remote, local).is_ok());
        assert!(parse_hello(&hello, 0, local, remote).is_err());
    }
}
