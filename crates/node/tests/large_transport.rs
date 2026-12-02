#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_node::{
    consensus::ValidatorConfig,
    runtime::{RunningNode, RuntimeConfig},
    wallet,
};
use qtsos_protocol::{safe_rlp as r, ChainSpec};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn authenticated_stalled_peer_is_evicted_without_stopping_rpc_or_block_production() {
    use alloy_primitives::bytes::Bytes;
    use futures::{SinkExt, StreamExt};
    let keys = common::keys(1);
    let mut g: Value =
        serde_json::from_slice(&common::genesis_json(&keys, json!({}), 30000)).unwrap();
    g["config"]["chainId"] = json!(188868);
    g["config"]["qbft"]["blockperiodseconds"] = json!(1);
    let spec = ChainSpec::from_json(&serde_json::to_vec(&g).unwrap()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut c = config(root.path());
    c.resources.p2p_read_timeout_seconds = 2;
    validator(&mut c, root.path(), &keys[0]);
    let node = RunningNode::start(c, spec.clone()).await.unwrap();
    let peer: qtsos_node::network::PeerAddress = node.enode.parse().unwrap();
    let key = secp256k1::SecretKey::from_slice(&[0x77; 32]).unwrap();
    let tcp = tokio::net::TcpStream::connect(node.p2p_addr).await.unwrap();
    let mut stream = qtsos_rlpx::stream::ECIESStream::connect(tcp, key, peer.id)
        .await
        .unwrap();
    let hello = r::list(&[
        r::number(5),
        r::bytes(b"local-stalled-test"),
        r::list(&[r::list(&[r::bytes(b"eth"), r::number(68)])]),
        r::number(0),
        r::bytes(qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1)).as_slice()),
    ]);
    let mut packet = vec![0x80];
    packet.extend(hello);
    stream.send(Bytes::from(packet)).await.unwrap();
    stream.next().await.unwrap().unwrap();
    let genesis = spec.genesis.hash().unwrap();
    let status = r::list(&[
        r::number(68),
        r::number(188868),
        r::number(1),
        r::bytes(genesis.as_slice()),
        r::bytes(genesis.as_slice()),
        r::list(&[
            r::bytes(&crc32fast::hash(genesis.as_slice()).to_be_bytes()),
            r::number(0),
        ]),
    ]);
    let mut packet = vec![0x10];
    packet.extend(snap::raw::Encoder::new().compress_vec(&status).unwrap());
    stream.send(Bytes::from(packet)).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while rpc(&node, "net_peerCount", json!([])).await != "0x1" {
        assert!(
            Instant::now() < deadline,
            "local peer failed Status authentication"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Keep the authenticated socket open but send no further encrypted frames.
    tokio::time::sleep(Duration::from_millis(2800)).await;
    assert_eq!(
        rpc(&node, "net_peerCount", json!([])).await,
        "0x0",
        "stalled authenticated peer retained its slot"
    );
    let metrics = reqwest::get(format!("http://{}/metrics", node.http_addr))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("qtsos_p2p_read_timeouts_total 1"),
        "{metrics}"
    );
    assert_ne!(rpc(&node, "eth_blockNumber", json!([])).await, "0x0");
    node.shutdown().await.unwrap();
    drop(stream);
}

fn config(root: &Path) -> RuntimeConfig {
    let mut c = RuntimeConfig::new(root.join("network"), root.join("chain"), 188868);
    // This suite explicitly opts into the enlarged, consistently configured test profile.
    c.resources.proposal_target_bytes = 14 * 1024 * 1024;
    c.p2p_listen = "127.0.0.1:0".parse().unwrap();
    c.http_listen = "127.0.0.1:0".parse().unwrap();
    c
}

#[tokio::test]
async fn encrypted_transport_enforces_authenticated_body_and_send_limits() {
    use alloy_primitives::bytes::Bytes;
    use futures::{SinkExt, StreamExt};
    let key = secp256k1::SecretKey::from_slice(&[1; 32]).unwrap();
    let other = secp256k1::SecretKey::from_slice(&[2; 32]).unwrap();
    let (a, b) = tokio::io::duplex(32768);
    let (server, client) = tokio::join!(
        qtsos_rlpx::stream::ECIESStream::incoming(a, key),
        qtsos_rlpx::stream::ECIESStream::connect(
            b,
            other,
            qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1))
        )
    );
    let mut server = server.unwrap();
    let mut client = client.unwrap();
    client.send(Bytes::from(vec![1; 32])).await.unwrap();
    server.next().await.unwrap().unwrap();
    server.set_frame_limit(4096).unwrap();
    client.send(Bytes::from(vec![1; 8192])).await.unwrap();
    let failure = server.next().await.unwrap().unwrap_err();
    assert!(failure
        .to_string()
        .contains("declared body exceeds frame resource budget"));
    client.set_frame_limit(4096).unwrap();
    assert!(client.send(Bytes::from(vec![1; 4097])).await.is_err());
    assert!(client.set_frame_limit(0x0100_0000).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_reader_times_out_large_body_while_healthy_peer_can_still_sync() {
    use alloy_primitives::bytes::Bytes;
    use futures::{SinkExt, StreamExt};
    use rand::{RngCore, SeedableRng};
    let keys = common::keys(1);
    let sender = common::address(&keys[0]);
    let mut g: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"0x1000000000000000000000000000000"}}),
        30000,
    ))
    .unwrap();
    g["config"]["chainId"] = json!(188868);
    g["gasLimit"] = json!("0x29b92700");
    let spec = ChainSpec::from_json(&serde_json::to_vec(&g).unwrap()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.resources.p2p_write_timeout_seconds = 1;
    cfg.resources.p2p_queue_timeout_seconds = 1;
    let mut chain = qtsos_chain::Chain::open(&cfg.chain_dir, spec.clone()).unwrap();
    let mut data = vec![0; 6 * 1024 * 1024];
    rand::rngs::StdRng::seed_from_u64(777).fill_bytes(&mut data);
    let tx = executed::sign_transaction(
        0,
        vec![
            r::number(0),
            r::number(2_000_000_000),
            r::number(120_000_000),
            r::bytes(&[0x99; 20]),
            r::number(0),
            r::bytes(&data),
        ],
        &keys[0],
        Some(188868),
    );
    let proposal = chain.build_proposal(sender, 0, 3, None, vec![tx]).unwrap();
    let header = common::sign(&proposal.header, &keys);
    let block = qtsos_chain::replace_round(
        &proposal,
        0,
        qtsos_protocol::shieldbft::ExtraData::decode(&header.extra_data)
            .unwrap()
            .seals,
    )
    .unwrap();
    chain.import(&block).unwrap();
    let hash = block.header.hash().unwrap();
    drop(chain);
    drop(data);
    let node = RunningNode::start(cfg, spec.clone()).await.unwrap();
    let peer: qtsos_node::network::PeerAddress = node.enode.parse().unwrap();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(1024).unwrap();
    let tcp = socket.connect(node.p2p_addr).await.unwrap();
    let key = secp256k1::SecretKey::from_slice(&[0x77; 32]).unwrap();
    let mut stream = qtsos_rlpx::stream::ECIESStream::connect(tcp, key, peer.id)
        .await
        .unwrap();
    let hello = r::list(&[
        r::number(5),
        r::bytes(b"local-slow-reader"),
        r::list(&[r::list(&[r::bytes(b"eth"), r::number(68)])]),
        r::number(0),
        r::bytes(qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1)).as_slice()),
    ]);
    let mut packet = vec![0x80];
    packet.extend(hello);
    stream.send(Bytes::from(packet)).await.unwrap();
    stream.next().await.unwrap().unwrap();
    let genesis = spec.genesis.hash().unwrap();
    let status = r::list(&[
        r::number(68),
        r::number(188868),
        r::number(1),
        r::bytes(genesis.as_slice()),
        r::bytes(genesis.as_slice()),
        r::list(&[
            r::bytes(&crc32fast::hash(genesis.as_slice()).to_be_bytes()),
            r::number(0),
        ]),
    ]);
    let mut packet = vec![0x10];
    packet.extend(snap::raw::Encoder::new().compress_vec(&status).unwrap());
    stream.send(Bytes::from(packet)).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while rpc(&node, "net_peerCount", json!([])).await != "0x1" {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let request = r::list(&[r::number(77), r::list(&[r::bytes(hash.as_slice())])]);
    let mut packet = vec![0x15];
    packet.extend(snap::raw::Encoder::new().compress_vec(&request).unwrap());
    stream.send(Bytes::from(packet)).await.unwrap();
    // No further reads: the 6 MiB high-entropy body cannot fit this socket's receive window.
    let deadline = Instant::now() + Duration::from_secs(6);
    while rpc(&node, "net_peerCount", json!([])).await != "0x0" {
        assert!(
            Instant::now() < deadline,
            "slow reader retained a peer slot"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let metrics = reqwest::get(format!("http://{}/metrics", node.http_addr))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("qtsos_p2p_write_timeouts_total 1"),
        "{metrics}"
    );
    drop(stream);
    let healthy_root = tempfile::tempdir().unwrap();
    let mut healthy_config = config(healthy_root.path());
    healthy_config.peers.push(node.enode.parse().unwrap());
    let healthy = RunningNode::start(healthy_config, spec).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while rpc(&healthy, "eth_blockNumber", json!([])).await != "0x1" {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        rpc(&healthy, "eth_getBlockByNumber", json!(["0x1", false])).await["hash"],
        json!(hash)
    );
    healthy.shutdown().await.unwrap();
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_peer_fetches_every_large_pending_transaction_from_announcements() {
    let keys = common::keys(1);
    let sender = common::address(&keys[0]);
    let mut g: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"0x1000000000000000000000000000000"}}),
        30000,
    ))
    .unwrap();
    g["config"]["chainId"] = json!(188868);
    g["gasLimit"] = json!("0x29b92700");
    let spec = ChainSpec::from_json(&serde_json::to_vec(&g).unwrap()).unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let first = RunningNode::start(config(a.path()), spec.clone())
        .await
        .unwrap();
    for nonce in 0..2 {
        let fields = vec![
            r::number(nonce),
            r::number(2_000_000_000),
            r::number(60_000_000),
            r::bytes(&[0x99; 20]),
            r::number(0),
            r::bytes(&vec![1; 3 * 1024 * 1024]),
        ];
        let tx = executed::sign_transaction(0, fields, &keys[0], Some(188868));
        rpc(
            &first,
            "eth_sendRawTransaction",
            json!([format!("0x{}", hex::encode(tx))]),
        )
        .await;
    }
    let mut cfg = config(b.path());
    cfg.peers.push(first.enode.parse().unwrap());
    let late = RunningNode::start(cfg, spec).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if rpc(&late, "eth_getTransactionCount", json!([sender, "pending"])).await == "0x2" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "large pooled transaction response lost its unreturned suffix"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    late.shutdown().await.unwrap();
    first.shutdown().await.unwrap();
}
fn validator(c: &mut RuntimeConfig, root: &Path, key: &k256::ecdsa::SigningKey) {
    wallet::write_private(&root.join("password"), b"public-test-password").unwrap();
    wallet::create(
        &root.join("validator.json"),
        b"public-test-password",
        Some(secp256k1::SecretKey::from_slice(&key.to_bytes()).unwrap()),
    )
    .unwrap();
    c.validator = Some(ValidatorConfig {
        keystore: root.join("validator.json"),
        password_file: root.join("password"),
        vote_rpc: false,
    });
}
async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
    let reply = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap()
        .post(format!("http://{}/", node.http_addr))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap();
    let status = reply.status();
    let body = reply.text().await.unwrap();
    assert!(status.is_success(), "{method} HTTP {status}: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v.get("error").is_none(), "{method}: {v}");
    v["result"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_persisted_transactions_form_qbft_block_and_sync_to_late_peer() {
    let keys = common::keys(3);
    let sender = common::address(&keys[0]);
    let mut g: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"0x1000000000000000000000000000000"}}),
        30000,
    ))
    .unwrap();
    g["config"]["chainId"] = json!(188868);
    g["gasLimit"] = json!("0x29b92700");
    g["config"]["qbft"]["blockperiodseconds"] = json!(1);
    g["config"]["qbft"]["requesttimeoutseconds"] = json!(3);
    let spec = ChainSpec::from_json(&serde_json::to_vec(&g).unwrap()).unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let c = tempfile::tempdir().unwrap();
    let staging = RunningNode::start(config(a.path()), spec.clone())
        .await
        .unwrap();
    let input = vec![1; 6 * 1024 * 1024];
    let recipient = qtsos_protocol::Address::from([0x99; 20]);
    let mut hashes = Vec::new();
    for nonce in 0..2 {
        let fields = vec![
            r::number(nonce),
            r::number(2_000_000_000),
            r::number(120_000_000),
            r::bytes(recipient.as_slice()),
            r::number(0),
            r::bytes(&input),
        ];
        let raw = executed::sign_transaction(0, fields, &keys[0], Some(188868));
        let hash = qtsos_protocol::keccak256(&raw);
        assert_eq!(
            rpc(
                &staging,
                "eth_sendRawTransaction",
                json!([format!("0x{}", hex::encode(raw))])
            )
            .await,
            json!(hash)
        );
        hashes.push(hash);
    }
    staging.shutdown().await.unwrap();
    let mut bc = config(b.path());
    validator(&mut bc, b.path(), &keys[1]);
    let second = RunningNode::start(bc, spec.clone()).await.unwrap();
    let mut ac = config(a.path());
    validator(&mut ac, a.path(), &keys[0]);
    ac.peers.push(second.enode.parse().unwrap());
    let first = RunningNode::start(ac, spec.clone()).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let height = loop {
        let receipts = rpc(&second, "eth_getTransactionReceipt", json!([hashes[1]])).await;
        if !receipts.is_null() {
            break receipts["blockNumber"].clone();
        }
        assert!(
            Instant::now() < deadline,
            "large QBFT proposal did not finalize"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let block = rpc(&first, "eth_getBlockByNumber", json!([height, false])).await;
    assert_eq!(block["transactions"], json!(hashes));
    let mut cc = config(c.path());
    cc.peers.push(first.enode.parse().unwrap());
    let late = RunningNode::start(cc, spec).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let got = rpc(&late, "eth_getBlockByNumber", json!([height, false])).await;
        if !got.is_null() {
            assert_eq!(got["hash"], block["hash"]);
            break;
        }
        assert!(Instant::now() < deadline, "large block body did not sync");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for hash in hashes {
        let receipt = rpc(&first, "eth_getTransactionReceipt", json!([hash])).await;
        assert_eq!(receipt["status"], "0x1");
        assert_eq!(receipt["gasUsed"], format!("0x{:x}", 100_684_296));
        assert_eq!(
            rpc(&late, "eth_getTransactionReceipt", json!([hash])).await,
            receipt
        );
    }
    late.shutdown().await.unwrap();
    first.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
}
