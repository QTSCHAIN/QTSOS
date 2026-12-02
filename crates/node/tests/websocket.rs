#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use futures::{SinkExt, StreamExt};
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use qtsos_protocol::{safe_rlp as r, Address, ChainSpec};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
fn spec() -> ChainSpec {
    let keys = common::keys(5);
    let mut genesis: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({common::address(&keys[0]).to_string(): {"balance":"1000000000000000000000000"}}),
        30000,
    ))
    .unwrap();
    genesis["config"]["chainId"] = json!(188868);
    ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap()
}
fn config(root: &Path) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(root.join("network"), root.join("chain"), 188868);
    config.p2p_listen = "127.0.0.1:0".parse().unwrap();
    config.http_listen = "127.0.0.1:0".parse().unwrap();
    config
}
fn transaction(nonce: u64) -> Vec<u8> {
    executed::sign_transaction(
        0,
        vec![
            r::number(nonce),
            r::number(2_000_000_000),
            r::number(21000),
            r::bytes(Address::with_last_byte(99).as_slice()),
            r::number(1),
            r::bytes(&[]),
        ],
        &common::keys(5)[0],
        Some(188868),
    )
}
async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .post(format!("http://{}/", node.http_addr))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}
async fn send(ws: &mut Socket, id: u64, method: &str, params: Value) {
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
}
async fn receive(ws: &mut Socket) -> Value {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match ws.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(_) => ws.flush().await.unwrap(),
                other => panic!("unexpected WebSocket message: {other:?}"),
            }
        }
    })
    .await
    .unwrap()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_notifications_use_standard_envelope_and_suppress_duplicate_transactions() {
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path()), spec())
        .await
        .unwrap();
    let (mut ws, _) = connect_async(format!("ws://{}/", node.http_addr))
        .await
        .unwrap();
    send(
        &mut ws,
        1,
        "eth_subscribe",
        json!(["newPendingTransactions"]),
    )
    .await;
    let ack = receive(&mut ws).await;
    assert_eq!(ack["id"], 1);
    let subscription = ack["result"].as_str().unwrap().to_owned();
    assert!(subscription.starts_with("0x"));
    let raw = transaction(0);
    let params = json!([format!("0x{}", hex::encode(&raw))]);
    let hash = qtsos_protocol::keccak256(&raw);
    assert_eq!(
        rpc(&node, "eth_sendRawTransaction", params.clone()).await["result"],
        json!(hash)
    );
    assert_eq!(
        receive(&mut ws).await,
        json!({"jsonrpc":"2.0","method":"eth_subscription", "params":{"subscription":subscription,"result":hash}})
    );
    assert_eq!(
        rpc(&node, "eth_sendRawTransaction", params).await["result"],
        json!(hash)
    );
    send(&mut ws, 2, "eth_chainId", json!([])).await;
    assert_eq!(
        receive(&mut ws).await,
        json!({"jsonrpc":"2.0","id":2,"result":"0x2e1c4"})
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn executed_qbft_blocks_publish_headers_and_filtered_logs_without_reverted_logs() {
    use qtsos_node::{consensus::ValidatorConfig, wallet};
    let keys = common::keys(1);
    let sender = common::address(&keys[0]);
    let contract = Address::with_last_byte(0xc0);
    let reverting = Address::with_last_byte(0xc1);
    let mut genesis: Value = serde_json::from_slice(&common::genesis_json(&keys,
        json!({sender.to_string():{"balance":"1000000000000000000000000"},
            contract.to_string():{"nonce":"0x1","code":"0x602a6000526022601160206000a200"},
            reverting.to_string():{"nonce":"0x1","code":"0x602a6000526022601160206000a260006000fd"}}), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    genesis["config"]["qbft"]["blockperiodseconds"] = json!(1);
    let spec = ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let keystore = root.path().join("validator.json");
    let password_file = root.path().join("password");
    let key = secp256k1::SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    wallet::write_private(&password_file, b"isolated-websocket-test").unwrap();
    wallet::create(&keystore, b"isolated-websocket-test", Some(key)).unwrap();
    let mut cfg = config(root.path());
    cfg.validator = Some(ValidatorConfig {
        keystore,
        password_file,
        vote_rpc: false,
    });
    let node = RunningNode::start(cfg, spec).await.unwrap();
    let (mut ws, _) = connect_async(format!("ws://{}/ws", node.http_addr))
        .await
        .unwrap();
    let t11 = format!("0x{:064x}", 0x11);
    let t22 = format!("0x{:064x}", 0x22);
    let t33 = format!("0x{:064x}", 0x33);
    let ids = subscribe_many(
        &mut ws,
        vec![
            json!(["newHeads"]),
            json!(["logs"]),
            json!(["logs", {"address":[contract],"topics":[null,[t22,t33]]}]),
            json!(["logs", {"topics":[t22]}]),
        ],
    )
    .await;
    let (heads, all, filtered, excluded) = (&ids[0], &ids[1], &ids[2], &ids[3]);
    let mut hashes = Vec::new();
    for (nonce, to) in [contract, reverting].into_iter().enumerate() {
        let signed = wallet::sign_transaction(
            &json!({"type":2,"chainId":188868,"nonce":nonce,"gas":100000,
            "maxFeePerGas":3_000_000_000u64,"maxPriorityFeePerGas":1_000_000_000,"to":to}),
            &key,
        )
        .unwrap();
        assert_eq!(
            rpc(&node, "eth_sendRawTransaction", json!([signed["raw"]])).await["result"],
            signed["hash"]
        );
        hashes.push(signed["hash"].clone());
    }
    let mut log = None;
    let mut filtered_log = None;
    let mut headers = Vec::new();
    let end = tokio::time::Instant::now() + Duration::from_secs(12);
    while log.is_none() || filtered_log.is_none() || headers.is_empty() {
        assert!(
            tokio::time::Instant::now() < end,
            "missing committed events"
        );
        let event = receive(&mut ws).await;
        assert_eq!(event["method"], "eth_subscription");
        let id = event["params"]["subscription"].as_str().unwrap();
        let result = event["params"]["result"].clone();
        assert_ne!(id, excluded.as_str());
        if id == heads.as_str() {
            assert!(result.get("transactions").is_none());
            assert!(result.get("uncles").is_none());
            let block = rpc(&node, "eth_getBlockByHash", json!([result["hash"], false])).await;
            for (field, value) in result.as_object().unwrap() {
                assert_eq!(block["result"][field], *value, "header {field}");
            }
            headers.push(result);
        } else if id == all.as_str() {
            assert!(log.replace(result).is_none());
        } else if id == filtered.as_str() {
            assert!(filtered_log.replace(result).is_none());
        } else {
            panic!("unknown subscription {id}");
        }
    }
    assert_eq!(log, filtered_log);
    let log = log.unwrap();
    assert_eq!(log["address"], json!(contract));
    assert_eq!(log["topics"], json!([t11, t22]));
    assert_eq!(log["data"], format!("0x{:064x}", 42));
    assert_eq!(log["removed"], false);
    assert_eq!(log["transactionHash"], hashes[0]);
    let receipt = rpc(&node, "eth_getTransactionReceipt", json!([hashes[0]])).await;
    assert_eq!(receipt["result"]["logs"], json!([log]));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let failed = rpc(&node, "eth_getTransactionReceipt", json!([hashes[1]])).await;
        if !failed["result"].is_null() {
            assert_eq!(failed["result"]["status"], "0x0");
            assert_eq!(failed["result"]["logs"], json!([]));
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let historical = rpc(
        &node,
        "eth_getLogs",
        json!([{"fromBlock":"0x0","toBlock":"latest","address":contract,"topics":[null,[t22]]}]),
    )
    .await;
    assert_eq!(historical["result"], json!([log]));
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_ownership_limits_origins_and_jsonrpc_errors_are_connection_scoped() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.websocket.max_connections = 2;
    cfg.websocket.max_subscriptions_per_connection = 1;
    cfg.websocket.max_subscriptions = 1;
    cfg.cors_origins.push("http://wallet.local".to_owned());
    let node = RunningNode::start(cfg, spec()).await.unwrap();
    let url = format!("ws://{}/", node.http_addr);
    let mut denied = url.clone().into_client_request().unwrap();
    denied
        .headers_mut()
        .insert("Origin", "http://untrusted.local".parse().unwrap());
    assert!(
        matches!(connect_async(denied).await, Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status().as_u16() == 403)
    );
    let mut allowed = url.clone().into_client_request().unwrap();
    allowed
        .headers_mut()
        .insert("Origin", "http://wallet.local".parse().unwrap());
    let (mut first, _) = connect_async(allowed).await.unwrap();
    let (mut second, _) = connect_async(&url).await.unwrap();
    assert!(
        matches!(connect_async(&url).await, Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status().as_u16() == 429)
    );
    first
        .send(Message::Text(
            json!({"jsonrpc":"2.0","method":"eth_subscribe","params":["newHeads"]})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    send(
        &mut first,
        1,
        "eth_subscribe",
        json!(["newPendingTransactions"]),
    )
    .await;
    let id = receive(&mut first).await["result"]
        .as_str()
        .unwrap()
        .to_owned();
    send(&mut first, 2, "eth_subscribe", json!(["newHeads"])).await;
    assert_eq!(receive(&mut first).await["error"]["code"], -32005);
    send(&mut second, 3, "eth_unsubscribe", json!([id])).await;
    assert_eq!(receive(&mut second).await["result"], false);
    send(&mut second, 4, "eth_subscribe", json!(["logs"])).await;
    assert_eq!(receive(&mut second).await["error"]["code"], -32005);
    send(&mut first, 5, "eth_unsubscribe", json!([id])).await;
    assert_eq!(receive(&mut first).await["result"], true);
    send(&mut first, 6, "eth_unsubscribe", json!([id])).await;
    assert_eq!(receive(&mut first).await["result"], false);
    let raw = transaction(3); // Accepted queued transactions also receive an admission event.
    assert!(rpc(
        &node,
        "eth_sendRawTransaction",
        json!([format!("0x{}", hex::encode(raw))])
    )
    .await
    .get("error")
    .is_none());
    send(&mut first, 7, "eth_chainId", json!([])).await;
    assert_eq!(receive(&mut first).await["id"], 7); // No notification after the cancellation acknowledgement.
    for params in [
        json!(["unknown"]),
        json!(["logs",{"fromBlock":"0x0"}]),
        json!(["logs",{"address":"bad"}]),
        json!(["logs",{"topics":[null,null,null,null,null]}]),
        json!(["newHeads", {}]),
        json!(["newPendingTransactions", true]),
    ] {
        send(&mut second, 8, "eth_subscribe", params).await;
        assert_eq!(receive(&mut second).await["error"]["code"], -32602);
    }
    second.send(Message::Text("{".into())).await.unwrap();
    assert_eq!(receive(&mut second).await["error"]["code"], -32700);
    second
        .send(Message::Text(
            json!([
                {"jsonrpc":"2.0","method":"eth_chainId"},
                {"jsonrpc":"2.0","id":9,"method":"eth_subscribe","params":["logs",{}]},
                {"jsonrpc":"2.0","id":10,"method":"eth_chainId"}
            ])
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let batch = receive(&mut second).await;
    assert_eq!(batch.as_array().unwrap().len(), 2);
    assert!(batch[0]["result"].as_str().unwrap().starts_with("0x"));
    assert_eq!(batch[1]["result"], "0x2e1c4");
    assert_eq!(
        rpc(&node, "eth_subscribe", json!(["logs"])).await["error"]["code"],
        -32601
    );
    second.close(None).await.unwrap();
    drop(second);
    // The server must release the global subscription permit on disconnect.
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        send(&mut first, 11, "eth_subscribe", json!(["newHeads"])).await;
        let r = receive(&mut first).await;
        if r.get("result").is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < end,
            "disconnect leaked subscription quota"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Even live, subscribed sockets cannot retain the chain DB after shutdown.
    node.shutdown().await.unwrap();
    drop(first);
    let restarted = RunningNode::start(config(root.path()), spec())
        .await
        .unwrap();
    let (mut fresh, _) = connect_async(format!("ws://{}/", restarted.http_addr))
        .await
        .unwrap();
    send(&mut fresh, 12, "eth_unsubscribe", json!([id])).await;
    assert_eq!(receive(&mut fresh).await["result"], false);
    restarted.shutdown().await.unwrap();
}

fn large_call_spec() -> ChainSpec {
    let keys = common::keys(5);
    let mut genesis: Value = serde_json::from_slice(&common::genesis_json(&keys,
        json!({Address::with_last_byte(0xd0).to_string():{"nonce":"0x1","code":"0x621000006000f3"}}), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap()
}
async fn stalled_reader(node: &RunningNode) -> Socket {
    let tcp = tokio::net::TcpSocket::new_v4().unwrap();
    tcp.set_recv_buffer_size(1024).unwrap();
    let tcp = tcp.connect(node.http_addr).await.unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async(
        format!("ws://{}/", node.http_addr),
        MaybeTlsStream::Plain(tcp),
    )
    .await
    .unwrap();
    for id in 0..8 {
        send(
            &mut socket,
            id,
            "eth_call",
            json!([{"to":Address::with_last_byte(0xd0),"gas":"0x4c4b40"},"latest"]),
        )
        .await;
    }
    socket
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_interrupts_blocked_outbound_queues_and_releases_database() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.websocket.max_connections = 1;
    cfg.websocket.send_timeout = Duration::from_secs(60);
    cfg.websocket.ping_interval = Duration::from_secs(60);
    let node = RunningNode::start(cfg, large_call_spec()).await.unwrap();
    let stalled = stalled_reader(&node).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    tokio::time::timeout(Duration::from_secs(3), node.shutdown())
        .await
        .unwrap()
        .unwrap();
    // Do not drop the peer before reopening: shutdown must release server state itself.
    let restarted = RunningNode::start(config(root.path()), large_call_spec())
        .await
        .unwrap();
    restarted.shutdown().await.unwrap();
    drop(stalled);
}

async fn reconnect_after_release(node: &RunningNode) -> Socket {
    let end = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        match connect_async(format!("ws://{}/", node.http_addr)).await {
            Ok((socket, _)) => return socket,
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status().as_u16() == 429 => {}
            other => panic!("unexpected reconnect: {other:?}"),
        }
        assert!(
            tokio::time::Instant::now() < end,
            "connection quota was not released"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_writers_expire_without_waiting_for_heartbeat_and_leave_rpc_usable() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.websocket.max_connections = 1;
    cfg.websocket.outbound_messages = 1;
    cfg.websocket.send_timeout = Duration::from_millis(100);
    cfg.websocket.ping_interval = Duration::from_secs(60);
    let node = RunningNode::start(cfg, large_call_spec()).await.unwrap();
    let reference = rpc(
        &node,
        "eth_call",
        json!([{"to":Address::with_last_byte(0xd0),"gas":"0x4c4b40"},"latest"]),
    )
    .await;
    assert_eq!(
        reference["result"].as_str().unwrap().len(),
        2 * 1024 * 1024 + 2
    );
    let stalled = stalled_reader(&node).await;
    let mut healthy = reconnect_after_release(&node).await;
    send(&mut healthy, 1, "eth_chainId", json!([])).await;
    assert_eq!(receive(&mut healthy).await["result"], "0x2e1c4");
    assert_eq!(
        rpc(&node, "eth_blockNumber", json!([])).await["result"],
        "0x0"
    );
    node.shutdown().await.unwrap();
    drop(stalled);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_reclaims_silent_connections_and_keeps_responsive_idle_clients() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.websocket.max_connections = 1;
    cfg.websocket.max_subscriptions = 1;
    cfg.websocket.ping_interval = Duration::from_millis(50);
    cfg.websocket.pong_timeout = Duration::from_millis(250);
    let node = RunningNode::start(cfg, spec()).await.unwrap();
    let (mut silent, _) = connect_async(format!("ws://{}/", node.http_addr))
        .await
        .unwrap();
    send(&mut silent, 1, "eth_subscribe", json!(["newHeads"])).await;
    assert!(receive(&mut silent).await["result"].is_string());
    let mut healthy = reconnect_after_release(&node).await;
    send(&mut healthy, 2, "eth_subscribe", json!(["newHeads"])).await;
    assert!(receive(&mut healthy).await["result"].is_string());
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut pings = 0;
        while pings < 3 {
            match healthy.next().await.unwrap().unwrap() {
                Message::Ping(_) => {
                    healthy.flush().await.unwrap();
                    pings += 1;
                }
                other => panic!("idle client unexpectedly received {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    send(&mut healthy, 3, "eth_chainId", json!([])).await;
    assert_eq!(receive(&mut healthy).await["id"], 3);
    node.shutdown().await.unwrap();
    drop(silent);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_output_and_input_close_only_the_affected_connection() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    // Exercise an explicitly small input policy; default input now admits large transactions.
    cfg.resources.max_transaction_bytes = 128 * 1024;
    cfg.websocket.outbound_bytes = 1024;
    let node = RunningNode::start(cfg, spec()).await.unwrap();
    let (mut ws, _) = connect_async(format!("ws://{}/", node.http_addr))
        .await
        .unwrap();
    send(&mut ws, 1, "eth_getBlockByNumber", json!(["0x0", false])).await;
    let close = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(close, Message::Close(Some(frame)) if u16::from(frame.code) == 1013));
    let (mut other, _) = connect_async(format!("ws://{}/", node.http_addr))
        .await
        .unwrap();
    // The server can reject the frame from its length header before the
    // client's complete payload has been written, producing BrokenPipe here.
    let _ = other
        .send(Message::Text("x".repeat(2 * 1024 * 1024 + 1).into()))
        .await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(3), other.next())
            .await
            .unwrap(),
        Some(Ok(Message::Close(_))) | Some(Err(_)) | None
    ));
    assert_eq!(
        rpc(&node, "eth_chainId", json!([])).await["result"],
        "0x2e1c4"
    );
    node.shutdown().await.unwrap();
}

async fn subscribe_many(ws: &mut Socket, params: Vec<Value>) -> Vec<String> {
    let batch = params.into_iter().enumerate().map(|(id, params)| json!({"jsonrpc":"2.0","id":id+1,"method":"eth_subscribe","params":params})).collect::<Vec<_>>();
    ws.send(Message::Text(json!(batch).to_string().into()))
        .await
        .unwrap();
    let response = receive(ws).await;
    let response = response.as_array().unwrap();
    assert_eq!(response.len(), batch.len());
    response
        .iter()
        .enumerate()
        .map(|(id, r)| {
            assert_eq!(r["id"], id + 1);
            r["result"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_p2p_imports_and_gossip_publish_live_events_without_replaying_history() {
    use qtsos_chain::Chain;
    use qtsos_protocol::Block;
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let contract = Address::with_last_byte(0xc0);
    let mut genesis: Value = serde_json::from_slice(&common::genesis_json(&keys,
        json!({sender.to_string():{"balance":"1000000000000000000000000"},contract.to_string():{"nonce":"0x1","code":"0x601160006000a100"}}), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    let spec = ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let mut source_config = config(a.path());
    let mut chain = Chain::open(&source_config.chain_dir, spec.clone()).unwrap();
    let call = executed::sign_transaction(
        0,
        vec![
            r::number(0),
            r::number(2_000_000_000),
            r::number(100000),
            r::bytes(contract.as_slice()),
            r::number(0),
            r::bytes(&[]),
        ],
        &keys[0],
        Some(188868),
    );
    let mut blocks = Vec::new();
    for transactions in [vec![call], vec![]] {
        let proposal = chain
            .build_proposal(sender, 0, chain.head().timestamp + 3, None, transactions)
            .unwrap();
        let header = common::sign(&proposal.header, &keys);
        let block = Block::decode(&r::list(&[
            header.raw,
            r::list(&proposal.transactions),
            r::list(&[]),
        ]))
        .unwrap();
        chain.import(&block).unwrap();
        blocks.push(block);
    }
    drop(chain);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    source_config.p2p_listen = listener.local_addr().unwrap();
    drop(listener);
    let key = secp256k1::SecretKey::from_slice(&[9; 32]).unwrap();
    std::fs::create_dir_all(&source_config.node_dir).unwrap();
    qtsos_node::wallet::write_private(
        &source_config.node_dir.join("p2p-key"),
        hex::encode(key.secret_bytes()).as_bytes(),
    )
    .unwrap();
    let peer = format!(
        "enode://{}@{}",
        hex::encode(qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1))),
        source_config.p2p_listen
    );
    let mut target_config = config(b.path());
    target_config.peers.push(peer.parse().unwrap());
    let target = RunningNode::start(target_config, spec.clone())
        .await
        .unwrap();
    let (mut ws, _) = connect_async(format!("ws://{}/", target.http_addr))
        .await
        .unwrap();
    let ids = subscribe_many(
        &mut ws,
        vec![
            json!(["newHeads"]),
            json!(["logs"]),
            json!(["newPendingTransactions"]),
        ],
    )
    .await;
    let source = RunningNode::start(source_config, spec).await.unwrap();
    let mut heights = Vec::new();
    let mut logs = Vec::new();
    let end = tokio::time::Instant::now() + Duration::from_secs(20);
    while heights.len() < 2 || logs.is_empty() {
        assert!(tokio::time::Instant::now() < end);
        let event = receive(&mut ws).await;
        let id = &event["params"]["subscription"];
        let result = &event["params"]["result"];
        if id == &ids[0] {
            heights.push(result["number"].clone());
            let block = rpc(
                &target,
                "eth_getBlockByHash",
                json!([result["hash"], false]),
            )
            .await;
            assert_eq!(block["result"]["stateRoot"], result["stateRoot"]);
        } else if id == &ids[1] {
            logs.push(result.clone());
        } else {
            panic!("mined historical transaction should not enter the live pool: {event}");
        }
    }
    assert_eq!(heights, json!(["0x1", "0x2"]).as_array().unwrap().to_vec());
    assert_eq!(logs.len(), 1);
    assert_eq!(
        logs[0]["blockHash"],
        json!(blocks[0].header.hash().unwrap())
    );
    assert_eq!(logs[0]["topics"], json!([format!("0x{:064x}", 0x11)]));
    let historical = rpc(
        &target,
        "eth_getLogs",
        json!([{"fromBlock":"0x0","toBlock":"latest"}]),
    )
    .await;
    assert_eq!(historical["result"], json!(logs));
    let raw = transaction(1);
    let expected = qtsos_protocol::keccak256(&raw);
    assert_eq!(
        rpc(
            &source,
            "eth_sendRawTransaction",
            json!([format!("0x{}", hex::encode(raw))])
        )
        .await["result"],
        json!(expected)
    );
    let pending = receive(&mut ws).await;
    assert_eq!(pending["params"]["subscription"], ids[2]);
    assert_eq!(pending["params"]["result"], json!(expected));
    // A new subscriber starts at the current sequence and receives no old blocks or pool entries.
    let new_ids = subscribe_many(
        &mut ws,
        vec![
            json!(["newHeads"]),
            json!(["logs"]),
            json!(["newPendingTransactions"]),
        ],
    )
    .await;
    assert_eq!(new_ids.len(), 3);
    send(&mut ws, 20, "eth_blockNumber", json!([])).await;
    assert_eq!(
        receive(&mut ws).await,
        json!({"jsonrpc":"2.0","id":20,"result":"0x2"})
    );
    target.shutdown().await.unwrap();
    source.shutdown().await.unwrap();
}
