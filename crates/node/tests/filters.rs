#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use futures::{SinkExt, StreamExt};
use qtsos_chain::Chain;
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use qtsos_protocol::{safe_rlp as r, shieldbft::ExtraData, Address, ChainSpec, B256};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};

fn config(root: &Path) -> RuntimeConfig {
    let mut c = RuntimeConfig::new(root.join("network"), root.join("chain"), 188868);
    c.p2p_listen = "127.0.0.1:0".parse().unwrap();
    c.http_listen = "127.0.0.1:0".parse().unwrap();
    c
}
fn chain_spec() -> ChainSpec {
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let mut genesis: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({
            sender.to_string():{"balance":"1000000000000000000"},
            contract().to_string():{"code":"0x6001600052600160206000a100"}
        }),
        3,
    ))
    .unwrap();
    genesis["config"]["chainId"] = json!(188868);
    ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap()
}
fn contract() -> Address {
    Address::with_last_byte(0x71)
}
fn tx(nonce: u64) -> Vec<u8> {
    executed::sign_transaction(
        0,
        vec![
            r::number(nonce),
            r::number(2_000_000_000),
            r::number(100000),
            r::bytes(contract().as_slice()),
            r::number(0),
            r::bytes(&[]),
        ],
        &common::keys(5)[0],
        Some(188868),
    )
}
async fn response(node: &RunningNode, method: &str, params: Value) -> Value {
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
async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
    let v = response(node, method, params).await;
    assert!(v.get("error").is_none(), "{method}: {v}");
    v["result"].clone()
}
async fn submit(node: &RunningNode, nonce: u64) -> Value {
    rpc(
        node,
        "eth_sendRawTransaction",
        json!([format!("0x{}", hex::encode(tx(nonce)))]),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p2p_imports_feed_log_block_and_pending_filters_with_shared_http_websocket_ids() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let spec = chain_spec();
    let keys = common::keys(5);
    let mut source_config = config(a.path());
    let mut chain = Chain::open(&source_config.chain_dir, spec.clone()).unwrap();
    let mut hashes = Vec::new();
    for nonce in 0..3 {
        let proposal = chain
            .build_proposal(
                common::address(&keys[0]),
                0,
                chain.head().timestamp + 3,
                None,
                vec![tx(nonce)],
            )
            .unwrap();
        let header = common::sign(&proposal.header, &keys[..4]);
        let block = qtsos_chain::replace_round(
            &proposal,
            0,
            ExtraData::decode(&header.extra_data).unwrap().seals,
        )
        .unwrap();
        chain.import(&block).unwrap();
        hashes.push(block.header.hash().unwrap());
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
    let mut cfg = config(b.path());
    cfg.peers.push(peer.parse().unwrap());
    let node = RunningNode::start(cfg, spec.clone()).await.unwrap();
    let logs=rpc(&node,"eth_newFilter",json!([{"fromBlock":"earliest","address":[contract()],"topics":[[B256::with_last_byte(1),B256::with_last_byte(2)]]}])).await;
    let defaults = rpc(&node, "eth_newFilter", json!([{}])).await;
    let narrow = rpc(
        &node,
        "eth_newFilter",
        json!([{"fromBlock":"0x2","toBlock":"0x3","topics":[B256::with_last_byte(1)]}]),
    )
    .await;
    assert_eq!(
        response(&node, "eth_getFilterLogs", json!([narrow])).await["error"]["code"],
        -32602
    );
    let rejected = rpc(
        &node,
        "eth_newFilter",
        json!([{"topics":[B256::with_last_byte(99)]}]),
    )
    .await;
    let blocks = rpc(&node, "eth_newBlockFilter", json!([])).await;
    let pending = rpc(&node, "eth_newPendingTransactionFilter", json!([])).await;
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([blocks])).await,
        json!([])
    );
    let hash = submit(&node, 3).await;
    assert_eq!(submit(&node, 3).await, hash);
    let source = RunningNode::start(source_config, spec).await.unwrap();
    let end = tokio::time::Instant::now() + Duration::from_secs(20);
    while rpc(&node, "eth_blockNumber", json!([])).await != "0x3" {
        assert!(tokio::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        response(&node, "eth_getFilterLogs", json!([blocks])).await["error"]["code"],
        -32000
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([blocks])).await,
        json!(hashes)
    );
    let historical = rpc(
        &node,
        "eth_getLogs",
        json!([{"fromBlock":"0x0","toBlock":"0x3","address":contract()}]),
    )
    .await;
    assert_eq!(historical.as_array().unwrap().len(), 3);
    let late = rpc(&node, "eth_newFilter", json!([{"fromBlock":"earliest"}])).await;
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([late])).await,
        json!([])
    );
    assert_eq!(
        rpc(&node, "eth_getFilterLogs", json!([late])).await,
        historical
    );
    assert_eq!(
        rpc(&node, "eth_getFilterLogs", json!([logs])).await,
        historical
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([logs])).await,
        historical
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([defaults])).await,
        historical
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([logs])).await,
        json!([])
    );
    assert_eq!(
        rpc(&node, "eth_getFilterLogs", json!([logs])).await,
        historical
    );
    assert_eq!(
        rpc(&node, "eth_getFilterLogs", json!([defaults])).await,
        json!([historical[2]])
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([narrow])).await,
        json!([historical[1], historical[2]])
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([rejected])).await,
        json!([])
    );
    let (mut ws, _) = connect_async(format!("ws://{}/ws", node.http_addr))
        .await
        .unwrap();
    let calls = json!([
        {"jsonrpc":"2.0","id":1,"method":"eth_getFilterChanges","params":[pending]},
        {"jsonrpc":"2.0","id":2,"method":"eth_getFilterChanges","params":[blocks]},
        {"jsonrpc":"2.0","id":3,"method":"eth_getFilterLogs","params":[logs]}
    ]);
    ws.send(Message::Text(calls.to_string().into()))
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let values: Vec<Value> = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(values[0]["result"], json!([hash]));
    assert_eq!(values[1]["result"], json!([]));
    assert_eq!(values[2]["result"], historical);
    ws.close(None).await.unwrap();
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([pending])).await,
        json!([])
    );
    assert_eq!(
        rpc(&node, "eth_getFilterLogs", json!([logs])).await,
        historical
    );
    assert_eq!(rpc(&node, "eth_uninstallFilter", json!([logs])).await, true);
    assert_eq!(
        rpc(&node, "eth_uninstallFilter", json!([logs])).await,
        false
    );
    assert_eq!(
        response(&node, "eth_getFilterChanges", json!([logs])).await["error"]["code"],
        -32000
    );
    source.shutdown().await.unwrap();
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_expiry_overrun_notifications_and_restart_are_explicit_and_bounded() {
    let root = tempfile::tempdir().unwrap();
    let spec = chain_spec();
    let mut cfg = config(root.path());
    cfg.filters.max_filters = 2;
    cfg.filters.pending_events = 2;
    cfg.filters.idle_timeout = Duration::from_secs(3);
    let node = RunningNode::start(cfg, spec.clone()).await.unwrap();
    let notification = reqwest::Client::new()
        .post(format!("http://{}/", node.http_addr))
        .json(&json!([
            {"jsonrpc":"2.0","method":"eth_newBlockFilter","params":[]},
            {"jsonrpc":"2.0","method":"eth_newFilter","params":[{}]}
        ]))
        .send()
        .await
        .unwrap();
    assert_eq!(notification.status(), 204);
    assert_eq!(
        rpc(&node, "qtsos_status", json!([])).await["rpcFilters"]["active"],
        0
    );
    let stale = rpc(&node, "eth_newPendingTransactionFilter", json!([])).await;
    for n in 0..3 {
        submit(&node, n).await;
    }
    for _ in 0..2 {
        assert_eq!(
            response(&node, "eth_getFilterChanges", json!([stale])).await["error"]["code"],
            -32005
        );
    }
    let healthy = rpc(&node, "eth_newPendingTransactionFilter", json!([])).await;
    assert_eq!(
        response(&node, "eth_newBlockFilter", json!([])).await["error"]["code"],
        -32005
    );
    let hash = submit(&node, 3).await;
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([healthy])).await,
        json!([hash])
    );
    assert_eq!(
        rpc(&node, "eth_uninstallFilter", json!([stale])).await,
        true
    );
    let old = rpc(&node, "eth_newBlockFilter", json!([])).await;
    tokio::time::sleep(Duration::from_millis(3300)).await;
    assert_eq!(
        response(&node, "eth_getFilterChanges", json!([old])).await["error"]["code"],
        -32000
    );
    assert_eq!(
        rpc(&node, "qtsos_status", json!([])).await["rpcFilters"]["active"],
        0
    );
    let before_restart = rpc(&node, "eth_newBlockFilter", json!([])).await;
    node.shutdown().await.unwrap();
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    assert_eq!(
        response(&node, "eth_getFilterChanges", json!([before_restart])).await["error"]["code"],
        -32000
    );
    let key = rpc(&node, "eth_newPendingTransactionFilter", json!([])).await;
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([key])).await,
        json!([])
    );
    let hash = submit(&node, 4).await;
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([key])).await,
        json!([hash])
    );
    for id in [
        json!("0x"),
        json!("-1"),
        json!(false),
        json!(null),
        json!("0xgg"),
    ] {
        assert_eq!(
            response(&node, "eth_getFilterChanges", json!([id])).await["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        response(&node, "eth_getFilterChanges", json!([])).await["error"]["code"],
        -32602
    );
    assert_eq!(
        response(&node, "eth_newPendingTransactionFilter", json!([true])).await["error"]["code"],
        -32602
    );
    assert_eq!(
        rpc(&node, "eth_uninstallFilter", json!(["0x01"])).await,
        false
    );
    node.shutdown().await.unwrap();
    let mut cfg = config(root.path());
    cfg.filters.max_filters = 0;
    assert!(RunningNode::start(cfg, chain_spec()).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_log_queries_remain_errors_while_narrow_queries_and_polling_work() {
    let root = tempfile::tempdir().unwrap();
    let spec = chain_spec();
    let keys = common::keys(5);
    let mut cfg = config(root.path());
    cfg.filters.max_result_bytes = 1024;
    let mut chain = Chain::open(&cfg.chain_dir, spec.clone()).unwrap();
    for nonce in 0..3 {
        let proposal = chain
            .build_proposal(
                common::address(&keys[0]),
                0,
                chain.head().timestamp + 3,
                None,
                vec![tx(nonce)],
            )
            .unwrap();
        let header = common::sign(&proposal.header, &keys[..4]);
        chain
            .import(
                &qtsos_chain::replace_round(
                    &proposal,
                    0,
                    ExtraData::decode(&header.extra_data).unwrap().seals,
                )
                .unwrap(),
            )
            .unwrap();
    }
    chain.prune_state().unwrap();
    drop(chain);
    let node = RunningNode::start(cfg, spec).await.unwrap();
    let wide = rpc(&node, "eth_newFilter", json!([{"fromBlock":"earliest"}])).await;
    let narrow = rpc(
        &node,
        "eth_newFilter",
        json!([{"fromBlock":"0x1","toBlock":"0x1"}]),
    )
    .await;
    for _ in 0..2 {
        assert_eq!(
            response(&node, "eth_getFilterLogs", json!([wide])).await["error"]["code"],
            -32005
        );
    }
    assert_eq!(
        rpc(&node, "eth_getFilterLogs", json!([narrow]))
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        rpc(&node, "eth_getFilterChanges", json!([wide])).await,
        json!([])
    );
    assert_eq!(
        rpc(&node, "qtsos_status", json!([])).await["rpcFilters"]["active"],
        2
    );
    assert_eq!(
        response(&node, "eth_newFilter", json!([{"blockHash":B256::ZERO}])).await["error"]["code"],
        -32602
    );
    assert_eq!(
        response(
            &node,
            "eth_newFilter",
            json!([{"address":vec![contract();500]}])
        )
        .await["error"]["code"],
        -32005
    );
    assert_eq!(
        rpc(&node, "qtsos_status", json!([])).await["rpcFilters"]["active"],
        2
    );
    node.shutdown().await.unwrap();
}
