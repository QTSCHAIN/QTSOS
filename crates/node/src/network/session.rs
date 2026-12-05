use super::wire::{self, Status, Wire, ETH, ISTANBUL};
use crate::{
    error,
    service::{blocking, Event, Node, PeerInfo},
    Result,
};
use alloy_primitives::B512;
use qtsos_protocol::{safe_rlp as r, Block, Header, B256};
use qtsos_rlpx::stream::ECIESStream;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::{broadcast, watch},
};

enum Request {
    Tip {
        hash: B256,
    },
    Anchor {
        number: u64,
        hash: B256,
    },
    Headers {
        first: u64,
        parent: B256,
        count: usize,
    },
    Bodies(Vec<Header>),
    Pooled(BTreeSet<B256>),
}
struct Pending {
    kind: Request,
    sent: Instant,
}
struct Session {
    wire: Wire,
    node: Arc<Node>,
    id: B512,
    next_id: u64,
    pending: BTreeMap<u64, Pending>,
    headers: VecDeque<Header>,
    announced: VecDeque<(B256, u64)>,
    remote_hash: B256,
    remote_number: Option<u64>,
    anchored: bool,
    known: BTreeSet<B256>,
    pending_block: Option<(B256, u64)>,
}
impl Session {
    fn remember(&mut self, hash: B256) {
        if self.known.len() >= 8192 {
            self.known.clear();
        }
        self.known.insert(hash);
    }
    async fn send_request(&mut self, code: u8, body: Vec<u8>, kind: Request) -> Result<()> {
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| error("P2P request ID overflow"))?;
        self.wire
            .send(ETH + code, wire::request(self.next_id, body))
            .await?;
        self.pending.insert(
            self.next_id,
            Pending {
                kind,
                sent: Instant::now(),
            },
        );
        Ok(())
    }
    async fn announce_pool(&mut self) -> Result<()> {
        let items = blocking(self.node.clone(), |node| {
            let state = node.state()?;
            Ok(state
                .pool
                .transactions()
                .filter(|_| state.chain.spec().hybrid.is_none())
                .map(|entry| {
                    (
                        entry.transaction.kind,
                        entry.raw.len() as u64,
                        entry.transaction.hash,
                    )
                })
                .collect::<Vec<_>>())
        })
        .await?;
        if !items.is_empty() {
            let types = items.iter().map(|(kind, _, _)| *kind).collect::<Vec<_>>();
            let sizes = r::list(
                &items
                    .iter()
                    .map(|(_, size, _)| r::number(*size))
                    .collect::<Vec<_>>(),
            );
            let hashes = r::list(
                &items
                    .iter()
                    .map(|(_, _, hash)| r::bytes(hash.as_slice()))
                    .collect::<Vec<_>>(),
            );
            for (_, _, hash) in &items {
                self.remember(*hash);
            }
            self.wire
                .send(ETH + 8, r::list(&[r::bytes(&types), sizes, hashes]))
                .await?;
        }
        Ok(())
    }
    fn update_remote(&self) -> Result<()> {
        if let Some(peer) = self.node.network()?.peers.get_mut(&self.id) {
            peer.best_hash = self.remote_hash;
            peer.best_number = self.remote_number;
        }
        Ok(())
    }
    async fn pump_pool(&mut self) -> Result<()> {
        if self
            .pending
            .values()
            .filter(|p| matches!(p.kind, Request::Pooled(_)))
            .count()
            >= 2
        {
            return Ok(());
        }
        let mut candidates = Vec::new();
        let mut bytes = 0u64;
        while let Some((_, size)) = self.announced.front() {
            if candidates.len() >= 128 || (!candidates.is_empty() && bytes + size > 2 * 1024 * 1024)
            {
                break;
            }
            if let Some((hash, size)) = self.announced.pop_front() {
                bytes += size;
                candidates.push(hash);
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        let needed = blocking(self.node.clone(), move |node| {
            let state = node.state()?;
            let mut needed = BTreeSet::new();
            for hash in candidates {
                if !state.pool.contains(hash) && state.chain.transaction_by_hash(hash)?.is_none() {
                    needed.insert(hash);
                }
            }
            Ok(needed)
        })
        .await?;
        if !needed.is_empty() {
            self.send_request(
                9,
                r::list(
                    &needed
                        .iter()
                        .map(|h| r::bytes(h.as_slice()))
                        .collect::<Vec<_>>(),
                ),
                Request::Pooled(needed),
            )
            .await?;
        }
        Ok(())
    }
    async fn pump(&mut self) -> Result<()> {
        self.pump_pool().await?;
        let (mut head, mut budget) = blocking(self.node.clone(), |node| {
            let state = node.state()?;
            let head = state.chain.head().clone();
            let remaining = state
                .sync_ceiling
                .map(|limit| limit.saturating_sub(head.number))
                .unwrap_or(u64::MAX);
            Ok((head, remaining))
        })
        .await?;
        if budget == 0 {
            self.headers.clear();
            return Ok(());
        }
        if self
            .pending
            .values()
            .any(|pending| !matches!(&pending.kind, Request::Pooled(_)))
        {
            return Ok(());
        }
        let Some(remote) = self.remote_number else {
            return self
                .send_request(
                    3,
                    r::list(&[
                        r::bytes(self.remote_hash.as_slice()),
                        r::number(1),
                        r::number(0),
                        r::number(0),
                    ]),
                    Request::Tip {
                        hash: self.remote_hash,
                    },
                )
                .await;
        };
        if !self.anchored {
            let number = head.number.min(remote);
            let hash = blocking(self.node.clone(), move |node| {
                Ok(node.state()?.chain.block(number)?.header.hash()?)
            })
            .await?;
            return self
                .send_request(
                    3,
                    r::list(&[r::number(number), r::number(1), r::number(0), r::number(0)]),
                    Request::Anchor { number, hash },
                )
                .await;
        }
        // The two empty trie commitments determine the entire London block body.
        // Reconstruct it locally, while still running the full consensus/execution import.
        // This removes a network round trip for empty history without trusting a hint.
        while budget > 0 {
            let Some(header) = self.headers.front() else {
                break;
            };
            if header.number != head.number.saturating_add(1)
                || header.parent_hash != head.hash()?
                || header.transactions_root != qtsos_protocol::block::ordered_root(&[])
                || header.ommers_hash != qtsos_protocol::keccak256(r::list(&[]))
            {
                break;
            }
            let header = self
                .headers
                .pop_front()
                .ok_or_else(|| error("empty header queue"))?;
            let block = Block::decode(&r::list(&[header.raw.clone(), r::list(&[]), r::list(&[])]))?;
            self.import(block).await?;
            head = header;
            budget -= 1;
        }
        if budget == 0 {
            self.headers.clear();
            return Ok(());
        }
        let mut bodies = Vec::new();
        let mut previous = head.hash()?;
        while bodies.len() < 128 && (bodies.len() as u64) < budget {
            let Some(header) = self.headers.pop_front() else {
                break;
            };
            if header.number <= head.number {
                let number = header.number;
                let own = blocking(self.node.clone(), move |node| {
                    Ok(node.state()?.chain.block(number)?.header.hash()?)
                })
                .await?;
                if own != header.hash()? {
                    return Err(error("downloaded header conflicts with finalized chain"));
                }
                continue;
            }
            if header.number != head.number + bodies.len() as u64 + 1
                || header.parent_hash != previous
            {
                return Err(error("downloaded header discontinuity"));
            }
            previous = header.hash()?;
            bodies.push(header);
        }
        if !bodies.is_empty() {
            let hashes = bodies
                .iter()
                .map(|header| Ok(r::bytes(header.hash()?.as_slice())))
                .collect::<Result<Vec<_>>>()?;
            return self
                .send_request(5, r::list(&hashes), Request::Bodies(bodies))
                .await;
        }
        if remote > head.number {
            let first = head
                .number
                .checked_add(1)
                .ok_or_else(|| error("height overflow"))?;
            // Besu 26.2.0 defaults to at most 512 headers and 128 bodies per request.
            // A peer returning a shorter prefix remains supported.
            let count = (remote - head.number).min(512).min(budget) as usize;
            self.send_request(
                3,
                r::list(&[
                    r::number(first),
                    r::number(count as u64),
                    r::number(0),
                    r::number(0),
                ]),
                Request::Headers {
                    first,
                    parent: head.hash()?,
                    count,
                },
            )
            .await?;
        }
        Ok(())
    }
    async fn import(&mut self, block: Block) -> Result<()> {
        let id = self.id;
        let report = blocking(self.node.clone(), move |node| node.import(&block, Some(id))).await?;
        if let Some(report) = report {
            eprintln!(
                "QTSOS imported #{} {} (native P2P, execution verified)",
                report.number, report.hash
            );
        }
        Ok(())
    }
    async fn response(&mut self, code: u8, payload: &[u8]) -> Result<()> {
        let (id, body) = wire::envelope(payload)?;
        let pending = self
            .pending
            .remove(&id)
            .ok_or_else(|| error("unsolicited or mismatched P2P response ID"))?;
        let root = r::decode(&body)?;
        let values = root.list()?;
        match (code, pending.kind) {
            (4, Request::Tip { hash }) => {
                if values.len() != 1 {
                    return Err(error("peer tip header missing"));
                }
                let header = Header::decode(values[0].raw)?;
                if header.hash()? != hash {
                    return Err(error("tip header hash mismatch"));
                }
                // A newer announcement can arrive while the Status tip request is in flight.
                // Never pair its hash with this older reply's height.
                if self
                    .remote_number
                    .is_none_or(|known| header.number >= known)
                {
                    self.remote_hash = hash;
                    self.remote_number = Some(header.number);
                }
                self.update_remote()?;
            }
            (4, Request::Anchor { number, hash }) => {
                if values.len() != 1 {
                    return Err(error("peer lacks finalized anchor header"));
                }
                let header = Header::decode(values[0].raw)?;
                if header.number != number || header.hash()? != hash {
                    return Err(error("peer finalized anchor mismatch"));
                }
                self.anchored = true;
            }
            (
                4,
                Request::Headers {
                    first,
                    parent,
                    count,
                },
            ) => {
                if values.is_empty() || values.len() > count {
                    return Err(error("invalid header response count"));
                }
                let mut previous = parent;
                for (offset, value) in values.iter().enumerate() {
                    let header = Header::decode(value.raw)?;
                    if header.number != first + offset as u64 || header.parent_hash != previous {
                        return Err(error("header batch discontinuity"));
                    }
                    previous = header.hash()?;
                    self.headers.push_back(header);
                }
            }
            (6, Request::Bodies(headers)) => {
                if values.is_empty() || values.len() > headers.len() {
                    return Err(error("peer did not supply requested block body"));
                }
                let mut headers = headers.into_iter();
                for value in values {
                    let header = headers
                        .next()
                        .ok_or_else(|| error("body response exceeds headers"))?;
                    let parts = value.list()?;
                    if parts.len() != 2 {
                        return Err(error(
                            "only pre-Shanghai two-field block bodies are supported",
                        ));
                    }
                    let block = Block::decode(&r::list(&[
                        header.raw,
                        parts[0].raw.to_vec(),
                        parts[1].raw.to_vec(),
                    ]))?;
                    self.import(block).await?;
                }
                // Peers may stop at a response byte limit; retry the unreturned suffix in order.
                for header in headers.collect::<Vec<_>>().into_iter().rev() {
                    self.headers.push_front(header);
                }
            }
            (10, Request::Pooled(mut requested)) => {
                for raw in wire::transaction_list(&body)? {
                    let hash = qtsos_protocol::keccak256(&raw);
                    if !requested.remove(&hash) {
                        return Err(error("unrequested/duplicate pooled transaction"));
                    }
                    let origin = self.id;
                    let _ = blocking(self.node.clone(), move |node| {
                        node.submit(raw, Some(origin))
                    })
                    .await;
                }
            }
            _ => return Err(error("P2P response type does not match its request")),
        }
        Ok(())
    }
    async fn incoming(&mut self, code: u8, payload: Vec<u8>) -> Result<()> {
        if self.wire.qbft && (ISTANBUL + 0x12..=ISTANBUL + 0x15).contains(&code) {
            let hash = qtsos_protocol::keccak256(&payload);
            if !self.known.contains(&hash) {
                let id = self.id;
                blocking(self.node.clone(), move |node| {
                    node.consensus_receive(code - ISTANBUL, payload, id)
                })
                .await?;
                self.remember(hash);
            }
            return Ok(());
        }
        match code {
            1 => {
                return Err(error(format!(
                    "peer disconnected: 0x{}",
                    hex::encode(payload)
                )))
            }
            2 => self.wire.send(3, r::list(&[])).await?,
            3 => {}
            code if code == ETH => return Err(error("duplicate eth Status")),
            code if code >= ETH && matches!(code - ETH, 3 | 5 | 9 | 15) => {
                let (id, body) = wire::envelope(&payload)?;
                let response = blocking(self.node.clone(), move |node| {
                    serve_request(node, code - ETH, &body)
                })
                .await?;
                self.wire
                    .send(code + 1, wire::request(id, response))
                    .await?;
            }
            code if code >= ETH && matches!(code - ETH, 4 | 6 | 10 | 16) => {
                self.response(code - ETH, &payload).await?
            }
            code if code == ETH + 2 => {
                for raw in wire::transaction_list(&payload)? {
                    let hash = qtsos_protocol::keccak256(&raw);
                    self.remember(hash);
                    let origin = self.id;
                    let _ = blocking(self.node.clone(), move |node| {
                        node.submit(raw, Some(origin))
                    })
                    .await;
                }
            }
            code if code == ETH + 8 => {
                let root = r::decode(&payload)?;
                let f = root.list()?;
                if f.len() != 3 {
                    return Err(error("invalid eth/68 transaction announcement"));
                }
                let types = f[0].bytes()?;
                let sizes = f[1].list()?;
                let hashes = f[2].list()?;
                if hashes.len() > 4096 || hashes.len() != types.len() || hashes.len() != sizes.len()
                {
                    return Err(error("invalid transaction announcement lengths"));
                }
                for ((kind, size), hash) in types.iter().zip(sizes).zip(hashes) {
                    let hash = B256::from(qtsos_protocol::block::fixed::<32>(hash)?);
                    let size = size.u64()?;
                    if !self.known.contains(&hash)
                        && *kind <= 2
                        && size <= self.node.resources.max_transaction_bytes as u64
                    {
                        if self.announced.len() < 4096 {
                            self.announced.push_back((hash, size));
                        } else {
                            self.node
                                .metrics
                                .p2p_queue_drops
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    self.remember(hash);
                }
            }
            code if code == ETH + 1 => {
                let root = r::decode(&payload)?;
                let entries = root.list()?;
                if entries.len() > 1024 {
                    return Err(error("block announcement limit"));
                }
                for entry in entries {
                    let f = entry.list()?;
                    if f.len() != 2 {
                        return Err(error("malformed block announcement"));
                    }
                    let hash = B256::from(qtsos_protocol::block::fixed::<32>(&f[0])?);
                    let number = f[1].u64()?;
                    if self.remote_number.is_none_or(|height| number > height) {
                        self.remote_number = Some(number);
                        self.remote_hash = hash;
                    }
                }
                self.update_remote()?;
            }
            code if code == ETH + 7 => {
                let root = r::decode(&payload)?;
                let f = root.list()?;
                if f.len() != 2 {
                    return Err(error("malformed NewBlock"));
                }
                f[1].uint()?;
                let block = Block::decode(f[0].raw)?;
                let head = blocking(self.node.clone(), |node| {
                    Ok(node.state()?.chain.head().number)
                })
                .await?;
                if self
                    .remote_number
                    .is_none_or(|number| block.header.number > number)
                {
                    self.remote_number = Some(block.header.number);
                    self.remote_hash = block.header.hash()?;
                    self.update_remote()?;
                }
                if block.header.number <= head.saturating_add(1) {
                    self.import(block).await?;
                }
            }
            _ => return Err(error(format!("unsupported P2P message {code}"))),
        }
        Ok(())
    }
    async fn event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Consensus { code, hash, origin } => {
                if self.wire.qbft
                    && origin != Some(self.id)
                    && (origin.is_none() || !self.known.contains(&hash))
                {
                    if let Some(raw) = self.node.gossip(hash)? {
                        self.wire.send_slice(ISTANBUL + code, &raw).await?;
                        self.remember(hash);
                    }
                }
            }
            Event::Transaction { hash, origin } => {
                if origin != Some(self.id) && !self.known.contains(&hash) {
                    let entry = blocking(self.node.clone(), move |node| {
                        Ok(node
                            .state()?
                            .pool
                            .get(hash)
                            .map(|v| (v.transaction.kind, v.raw.len())))
                    })
                    .await?;
                    if let Some((kind, size)) = entry {
                        self.wire
                            .send(
                                ETH + 8,
                                r::list(&[
                                    r::bytes(&[kind]),
                                    r::list(&[r::number(size as u64)]),
                                    r::list(&[r::bytes(hash.as_slice())]),
                                ]),
                            )
                            .await?;
                        self.remember(hash);
                    }
                }
            }
            Event::Block {
                hash,
                number,
                origin,
            } => {
                if origin != Some(self.id)
                    && self
                        .pending_block
                        .is_none_or(|(_, previous)| number > previous)
                {
                    self.pending_block = Some((hash, number));
                }
            }
        }
        Ok(())
    }
}

fn serve_request(node: &Node, code: u8, body: &[u8]) -> Result<Vec<u8>> {
    let root = r::decode(body)?;
    let params = root.list()?;
    let state = node.state()?;
    let mut output = Vec::new();
    let mut bytes = 0usize;
    if code == 3 {
        if params.len() != 4 {
            return Err(error("invalid GetBlockHeaders"));
        }
        let origin = params[0].bytes()?;
        let first = if origin.len() == 32 {
            state
                .chain
                .block_by_hash(B256::from_slice(origin))?
                .map(|block| block.header.number)
        } else {
            Some(params[0].u64()?)
        };
        let count = params[1].u64()?.min(128);
        let step = params[2]
            .u64()?
            .checked_add(1)
            .ok_or_else(|| error("header skip overflow"))?;
        let reverse = params[3].u64()?;
        if reverse > 1 {
            return Err(error("invalid header direction"));
        }
        if let Some(mut number) = first {
            for _ in 0..count {
                if number > state.chain.head().number {
                    break;
                }
                let raw = state.chain.block(number)?.header.raw;
                bytes += raw.len();
                if bytes > 2 * 1024 * 1024 {
                    break;
                }
                output.push(raw);
                let next = if reverse == 1 {
                    number.checked_sub(step)
                } else {
                    number.checked_add(step)
                };
                if let Some(next) = next {
                    number = next;
                } else {
                    break;
                }
            }
        }
    } else {
        if params.len() > 1024 {
            return Err(error("P2P request hash limit"));
        }
        for hash in params {
            if output.len() >= 128 {
                break;
            }
            let hash = B256::from(qtsos_protocol::block::fixed::<32>(hash)?);
            let raw = if code == 9 {
                state
                    .pool
                    .get(hash)
                    .map(|tx| wire::encoded_transaction(&tx.raw))
            } else {
                match state.chain.block_by_hash(hash)? {
                    None => None,
                    Some(block) if code == 5 => {
                        let root = r::decode(&block.raw)?;
                        let parts = root.list()?;
                        Some(r::list(&[parts[1].raw.to_vec(), parts[2].raw.to_vec()]))
                    }
                    Some(block) => Some(r::list(
                        &state
                            .chain
                            .receipts(block.header.number)?
                            .iter()
                            .map(|raw| wire::encoded_transaction(raw))
                            .collect::<Vec<_>>(),
                    )),
                }
            };
            if let Some(raw) = raw {
                if raw.len() > node.resources.p2p_message_bytes - 1024 {
                    return Err(error("requested body exceeds P2P packet limit"));
                }
                if bytes + raw.len() > 2 * 1024 * 1024 && !output.is_empty() {
                    break;
                }
                bytes += raw.len();
                output.push(raw);
            }
        }
    }
    Ok(r::list(&output))
}

pub(super) async fn run(
    stream: ECIESStream<TcpStream>,
    node: Arc<Node>,
    local_id: B512,
    port: u16,
    incoming: bool,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let mut wire = Wire::new(stream);
    wire.configure(&node)?;
    let id = wire.remote_id();
    let client = wire
        .hello_qbft(local_id, port, node.has_validator()?)
        .await?;
    let status = blocking(node.clone(), |node| {
        let state = node.state()?;
        let genesis = state.chain.genesis_hash()?;
        Ok(Status {
            network_id: node.network()?.network_id,
            head: state.chain.head().hash()?,
            genesis,
            fork: crc32fast::hash(genesis.as_slice()).to_be_bytes(),
            height: state.chain.head().number,
        })
    })
    .await?;
    wire.send(ETH, status.encode()).await?;
    let remote = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (code, payload) = wire.receive().await?;
            if code == ETH {
                return Status::decode(&payload, &status);
            }
            if code == 2 {
                wire.send(3, r::list(&[])).await?;
            } else if wire.qbft && (ISTANBUL + 0x12..=ISTANBUL + 0x15).contains(&code) {
                // No consensus side effects before chain/genesis Status authentication.
                continue;
            } else {
                return Err(error(format!(
                    "expected eth Status, received {code}: {}",
                    hex::encode(payload)
                )));
            }
        }
    })
    .await
    .map_err(|_| error("eth Status timeout"))??;
    let _registration = node.register(PeerInfo {
        id,
        client,
        incoming,
        best_hash: remote.head,
        best_number: None,
    })?;
    let mut events = node.events.subscribe();
    wire.start_reader(node.clone())?;
    let mut session = Session {
        wire,
        node,
        id,
        next_id: 0,
        pending: BTreeMap::new(),
        headers: VecDeque::new(),
        announced: VecDeque::new(),
        remote_hash: remote.head,
        remote_number: None,
        anchored: false,
        known: BTreeSet::new(),
        pending_block: None,
    };
    session.announce_pool().await?;
    session.pump().await?;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_message = Instant::now();
    let mut window = Instant::now();
    let mut messages = 0usize;
    while !*stop.borrow() {
        tokio::select! {
            _=stop.changed()=>break,
            message=session.wire.receive()=>{
                let (code,payload)=message?;
                if window.elapsed()>Duration::from_secs(1){window=Instant::now();messages=0;}
                messages+=1;
                if messages>256{session.node.metrics.p2p_rate_limited.fetch_add(1,std::sync::atomic::Ordering::Relaxed);return Err(error("peer receive message rate limit"));}
                last_message=Instant::now();session.incoming(code,payload).await?;session.pump().await?;
            }
            event=events.recv()=>match event {
                Ok(event)=>session.event(event).await?,
                Err(broadcast::error::RecvError::Lagged(_))=>{
                    session.announce_pool().await?;
                    let head=blocking(session.node.clone(),|node|Ok(node.state()?.chain.head().clone())).await?;
                    session.pending_block=Some((head.hash()?,head.number));
                },
                Err(broadcast::error::RecvError::Closed)=>break,
            },
            _=tick.tick()=>{
                if let Some((hash,number))=session.pending_block.take(){
                    session.wire.send(ETH+1,r::list(&[r::list(&[r::bytes(hash.as_slice()),r::number(number)])])).await?;
                }
                if session.pending.values().any(|pending|pending.sent.elapsed()>Duration::from_secs(session.node.resources.p2p_request_timeout_seconds)){return Err(error("eth request timeout"));}
                if last_message.elapsed()>Duration::from_secs(90){return Err(error("peer idle timeout"));}
                let ping_after=Duration::from_millis((session.node.resources.p2p_read_timeout_seconds*1000/3).min(10000));
                if last_message.elapsed()>ping_after {session.wire.send(2,r::list(&[])).await?;}
                session.pump().await?;
            }
        }
    }
    let _ = session.wire.send(1, r::list(&[r::number(8)])).await;
    Ok(())
}
