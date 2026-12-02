#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/history.rs"]
mod fixture;
use futures::{SinkExt, StreamExt};
use qtsos_chain::Chain;
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use qtsos_protocol::{Address, U256};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};

fn config(root: &Path) -> RuntimeConfig {
    let mut c = RuntimeConfig::new(root.join("network"), root.join("chain"), 88868);
    c.p2p_listen = "127.0.0.1:0".parse().unwrap();
    c.http_listen = "127.0.0.1:0".parse().unwrap();
    c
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn historical_state_rpc_and_websocket_use_selected_roots_and_environment() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    chain.configure_state_history(4).unwrap();
    for n in 0..3 {
        fixture::append(&mut chain, n, (n + 1) * 11);
    }
    chain.prune_state().unwrap();
    let hash = chain.block(1).unwrap().header.hash().unwrap();
    let sender = common::address(&common::keys(5)[0]);
    let expected_balance = chain
        .state_at(1)
        .unwrap()
        .account_info(sender)
        .unwrap()
        .unwrap()
        .balance;
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec.clone())
        .await
        .unwrap();
    let contract = fixture::contract();
    assert_eq!(
        rpc(&node, "qtsos_stateHistory", json!([])).await["result"]["windowBlocks"],
        4
    );
    for selector in [
        json!("0x1"),
        json!({"blockNumber":"0x1"}),
        json!({"blockHash":hash}),
        json!({"blockHash":hash,"requireCanonical":true}),
        json!({"blockHash":hash,"requireCanonical":false}),
    ] {
        assert_eq!(
            rpc(&node, "eth_getTransactionCount", json!([sender, selector])).await["result"],
            "0x1"
        );
        assert_eq!(
            rpc(&node, "eth_getBalance", json!([sender, selector])).await["result"],
            json!(format!("{expected_balance:#x}"))
        );
        assert_eq!(
            rpc(&node, "eth_getCode", json!([contract, selector])).await["result"],
            json!(format!("0x{}", hex::encode(fixture::code())))
        );
        let value = rpc(
            &node,
            "eth_getStorageAt",
            json!([contract, "0x0", selector]),
        )
        .await;
        assert_eq!(
            value["result"],
            json!(format!(
                "0x{}",
                hex::encode(U256::from(11).to_be_bytes::<32>())
            ))
        );
        let result = rpc(&node, "eth_call", json!([{"to":contract},selector])).await;
        let output = qtsos_protocol::decode_hex(result["result"].as_str().unwrap(), 1024).unwrap();
        assert_eq!(U256::from_be_slice(&output[32..64]), U256::from(1));
        assert_eq!(U256::from_be_slice(&output[64..96]), U256::from(3));
        assert!(
            rpc(&node, "eth_estimateGas", json!([{"to":contract},selector]))
                .await
                .get("result")
                .is_some()
        );
    }
    for tag in ["latest", "safe", "finalized"] {
        assert_eq!(
            rpc(&node, "eth_getTransactionCount", json!([sender, tag])).await["result"],
            "0x3"
        );
    }
    assert_eq!(
        rpc(
            &node,
            "eth_getTransactionCount",
            json!([sender, "earliest"])
        )
        .await["result"],
        "0x0"
    );
    assert_eq!(
        rpc(&node, "eth_getTransactionCount", json!([sender, "pending"])).await["result"],
        "0x3"
    );
    for selector in [
        json!("pending"),
        json!("0x4"),
        json!({"blockHash":format!("0x{}","ff".repeat(32))}),
    ] {
        assert_eq!(
            rpc(&node, "eth_getBalance", json!([sender, selector])).await["error"]["code"],
            -32001
        );
    }
    for selector in [
        json!({}),
        json!({"blockNumber":"0x01"}),
        json!({"blockNumber":"latest"}),
        json!({"blockNumber":"0x1","requireCanonical":true}),
        json!({"blockHash":hash,"blockNumber":"0x1"}),
        json!({"blockHash":hash,"requireCanonical":"yes"}),
        json!({"blockHash":hash,"other":1}),
        json!(null),
    ] {
        assert_eq!(
            rpc(&node, "eth_getBalance", json!([sender, selector])).await["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        rpc(&node, "eth_call", json!([{"to":contract},"latest",{}])).await["error"]["code"],
        -32602
    );
    assert_eq!(
        rpc(
            &node,
            "eth_call",
            json!([{"to":contract,"stateOverride":{}}])
        )
        .await["error"]["code"],
        -32602
    );
    let (mut ws, _) = connect_async(format!("ws://{}/ws", node.http_addr))
        .await
        .unwrap();
    ws.send(Message::Text(json!({"jsonrpc":"2.0","id":42,"method":"eth_getTransactionCount","params":[sender,{"blockHash":hash}]}).to_string().into())).await.unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let response: Value = serde_json::from_str(response.to_text().unwrap()).unwrap();
    assert_eq!(response["result"], "0x1");
    ws.close(None).await.unwrap();
    node.shutdown().await.unwrap();
    let mut c = config(root.path());
    c.history_state_window = Some(2);
    let node = RunningNode::start(c, spec.clone()).await.unwrap();
    let error = rpc(&node, "eth_getBalance", json!([sender, "0x1"])).await;
    assert_eq!(error["error"]["code"], -32001);
    assert_eq!(error["error"]["data"]["earliestAvailableBlock"], "0x2");
    assert_eq!(
        rpc(&node, "eth_getBlockByNumber", json!(["0x1", false])).await["result"]["hash"],
        json!(hash)
    );
    node.shutdown().await.unwrap();
    let chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    chain.prune_state().unwrap();
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    assert_eq!(
        rpc(&node, "qtsos_stateHistory", json!([])).await["result"]["windowBlocks"],
        2
    );
    assert_eq!(
        rpc(&node, "eth_getTransactionCount", json!([sender, "0x2"])).await["result"],
        "0x2"
    );
    assert_eq!(
        rpc(&node, "eth_getBalance", json!([sender, "0x1"])).await["error"]["code"],
        -32001
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_catalog_is_served_and_rejects_unsupported_methods_and_extra_arguments() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec();
    let mut c = config(root.path());
    c.history_state_window = Some(0);
    assert!(RunningNode::start(c, spec.clone()).await.is_err());
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    let matrix = rpc(&node, "qtsos_rpcCapabilities", json!([])).await;
    assert_eq!(matrix["result"], qtsos_node::rpc_catalog::matrix());
    for method in matrix["result"]["methods"].as_array().unwrap() {
        let name = method["method"].as_str().unwrap();
        if method["status"] == "unsupported" || method["transports"] == json!(["websocket"]) {
            assert_eq!(
                rpc(&node, name, json!([])).await["error"]["code"],
                if method["status"] != "unsupported" && method["minParams"] != 0 {
                    -32602
                } else {
                    -32601
                },
                "{name}"
            );
        }
        if method["status"] != "unsupported" {
            let max = method["maxParams"].as_u64().unwrap() as usize;
            assert_eq!(
                rpc(&node, name, json!(vec![Value::Null; max + 1])).await["error"]["code"],
                -32602,
                "{name}"
            );
        }
    }
    assert_eq!(
        rpc(&node, "eth_getBalance", json!([Address::ZERO])).await["result"],
        "0x0"
    );
    node.shutdown().await.unwrap();
}
