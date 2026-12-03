#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/access_list.rs"]
mod fixture;
use futures::{SinkExt, StreamExt};
use qtsos_chain::Chain;
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use qtsos_protocol::{keccak256, safe_rlp as r, Address, B256, U256};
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
fn call(byte: u8) -> Value {
    json!({"from":fixture::sender(),"to":fixture::addr(byte),"gas":"0x186a0"})
}
fn expected(byte: u8, keys: Vec<B256>) -> Value {
    json!({"address":fixture::addr(byte),"storageKeys":keys})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_list_rpc_handles_historical_creation_reverts_and_websocket_without_state_changes() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec(None);
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    chain.configure_state_history(2).unwrap();
    let raw = executed::sign_transaction(
        0,
        vec![
            r::number(0),
            r::number(2_000_000_000),
            r::number(100000),
            r::bytes(fixture::addr(0x78).as_slice()),
            r::number(0),
            r::bytes(&U256::from(0x91).to_be_bytes::<32>()),
        ],
        &common::keys(5)[0],
        Some(88868),
    );
    fixture::import_signed(&mut chain, raw);
    chain.prune_state().unwrap();
    let hash0 = chain.block(0).unwrap().header.hash().unwrap();
    let hash1 = chain.head().hash().unwrap();
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec.clone())
        .await
        .unwrap();
    let head = rpc(&node, "eth_getBlockByNumber", json!(["latest", false])).await;
    for (selector, target) in [
        (json!("0x0"), 0x90),
        (json!({"blockHash":hash0,"requireCanonical":true}), 0x90),
        (json!({"blockNumber":"0x1"}), 0x91),
        (json!({"blockHash":hash1}), 0x91),
        (json!("safe"), 0x91),
        (json!("finalized"), 0x91),
    ] {
        let result = rpc(&node, "eth_createAccessList", json!([call(0x78), selector])).await;
        assert_eq!(
            result["result"]["accessList"],
            json!([expected(0x78, vec![B256::ZERO]), expected(target, vec![])]),
            "{result}"
        );
        assert!(result["result"].get("error").is_none());
    }
    // Omitted gas and block select the documented defaults.
    let literal = rpc(
        &node,
        "eth_createAccessList",
        json!([{"to":fixture::addr(0x70)}]),
    )
    .await;
    assert_eq!(literal["result"]["gasUsed"], "0x633d"); // 25,405 London gas.
    let mut seeded = call(0x70);
    seeded["accessList"] = json!([
        expected(0x70, vec![B256::ZERO, B256::ZERO]),
        expected(1, vec![]),
        expected(0x70, vec![])
    ]);
    assert_eq!(
        rpc(&node, "eth_createAccessList", json!([seeded])).await["result"],
        literal["result"]
    );
    let reverted = rpc(&node, "eth_createAccessList", json!([call(0x74)])).await;
    assert_eq!(reverted["result"]["error"], "execution reverted");
    assert_eq!(
        reverted["result"]["accessList"],
        json!([expected(0x74, vec![B256::ZERO])])
    );
    let mut out_of_gas = call(0x71);
    out_of_gas["gas"] = json!("0x6800");
    assert!(
        rpc(&node, "eth_createAccessList", json!([out_of_gas])).await["result"]["error"]
            .as_str()
            .unwrap()
            .contains("OutOfGas")
    );
    let constructor = json!({"from":fixture::sender(),"data":"0x602a60005500","nonce":"0x7","type":"0x4","gas":"0x186a0"});
    let digest = keccak256(r::list(&[
        r::bytes(fixture::sender().as_slice()),
        r::number(7),
    ]));
    let created = Address::from_slice(&digest.as_slice()[12..]);
    let built = rpc(&node, "eth_createAccessList", json!([constructor])).await;
    assert_eq!(
        built["result"]["accessList"],
        json!([{"address":created,"storageKeys":[B256::ZERO]}])
    );
    assert_eq!(built["result"]["gasUsed"], json!(format!("0x{:x}", 77378)));
    let calls = [
        json!([call(0x70)]),
        json!([call(0x74)]),
        json!([call(0x78),{"blockHash":hash0}]),
    ];
    let (mut ws, _) = connect_async(format!("ws://{}/ws", node.http_addr))
        .await
        .unwrap();
    let batch=calls.iter().enumerate().map(|(id,params)|json!({"jsonrpc":"2.0","id":id,"method":"eth_createAccessList","params":params})).collect::<Vec<_>>();
    ws.send(Message::Text(json!(batch).to_string().into()))
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let responses: Vec<Value> = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(responses.len(), calls.len());
    for result in responses {
        let id = result["id"].as_u64().unwrap() as usize;
        let mut expected = rpc(&node, "eth_createAccessList", calls[id].clone()).await;
        expected["id"] = json!(id);
        assert_eq!(result, expected);
    }
    ws.close(None).await.unwrap();
    assert_eq!(
        rpc(&node, "eth_getBlockByNumber", json!(["latest", false])).await,
        head
    );
    assert_eq!(
        rpc(
            &node,
            "eth_getTransactionCount",
            json!([fixture::sender(), "latest"])
        )
        .await["result"],
        "0x1"
    );
    assert_eq!(
        rpc(
            &node,
            "eth_getStorageAt",
            json!([fixture::addr(0x71), "0x0", "latest"])
        )
        .await["result"],
        json!(format!("0x{:064x}", 7))
    );
    assert_eq!(
        rpc(&node, "eth_getCode", json!([created, "latest"])).await["result"],
        "0x"
    );
    node.shutdown().await.unwrap();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    chain.audit().unwrap();
    chain.configure_state_history(1).unwrap();
    chain.prune_state().unwrap();
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    let pruned = rpc(&node, "eth_createAccessList", json!([call(0x78), "0x0"])).await;
    assert_eq!(pruned["error"]["code"], -32001);
    assert_eq!(pruned["error"]["data"]["requestedBlock"], "0x0");
    assert_eq!(
        rpc(&node, "eth_getBlockByNumber", json!(["0x0", false])).await["result"]["hash"],
        json!(hash0)
    );
    assert_eq!(
        rpc(&node, "eth_createAccessList", json!([call(0x70)])).await["result"],
        literal["result"]
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn access_list_rpc_rejects_malformed_unsupported_and_over_budget_requests_explicitly() {
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path()), fixture::spec(None))
        .await
        .unwrap();
    for (params, code) in [
        (json!([]), -32602),
        (json!([[]]), -32602),
        (json!([call(0x70), "latest", {}]), -32602),
        (json!([call(0x70), "pending"]), -32001),
        (json!([call(0x70), "0x1"]), -32001),
        (json!([call(0x70),{"blockHash":B256::ZERO}]), -32001),
        (
            json!([call(0x70),{"blockNumber":"0x0","blockHash":B256::ZERO}]),
            -32602,
        ),
        (json!([call(0x79)]), -32005),
        (json!([{"to":fixture::addr(0x70),"gas":"0x4c4b41"}]), -32005),
        (json!([{"to":fixture::addr(0x70),"value":"0x1"}]), -32000),
    ] {
        let result = rpc(&node, "eth_createAccessList", params).await;
        assert_eq!(result["error"]["code"], code, "{result}");
    }
    for (field, value) in [
        ("nonce", json!("0x00")),
        ("nonce", json!("0xffffffffffffffff")),
        ("nonce", json!(7)),
        ("type", json!("0x100")),
        ("type", json!("0x04")),
        ("stateOverride", json!({})),
        ("authorizationList", json!([])),
        ("blobVersionedHashes", json!([])),
        ("chainId", json!("0x1")),
    ] {
        let mut request = call(0x70);
        request[field] = value;
        let response = rpc(&node, "eth_createAccessList", json!([request])).await;
        assert_eq!(response["error"]["code"], -32602, "{field}: {response}");
    }
    for keys in [json!(["0x0"]), json!(vec![B256::ZERO.to_string(); 4097])] {
        let expected_code = if keys.as_array().unwrap().len() > 4096 {
            -32005
        } else {
            -32602
        };
        let result=rpc(&node,"eth_createAccessList",json!([{"to":fixture::addr(0x70),"accessList":[{"address":fixture::addr(0x70),"storageKeys":keys}]}])).await;
        assert_eq!(result["error"]["code"], expected_code, "{result}");
    }
    let many = vec![expected(0x90, vec![]); 1025];
    assert_eq!(
        rpc(&node, "eth_createAccessList", json!([{"accessList":many}])).await["error"]["code"],
        -32005
    );
    // Rejection never prevents a later independent healthy request.
    assert_eq!(
        rpc(&node, "eth_createAccessList", json!([call(0x70)])).await["result"]["gasUsed"],
        "0x633d"
    );
    node.shutdown().await.unwrap();
}
