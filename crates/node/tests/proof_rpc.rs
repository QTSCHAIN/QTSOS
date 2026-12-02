#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/history.rs"]
mod fixture;
#[path = "../../../tests/common/proof.rs"]
mod reference;
use futures::{SinkExt, StreamExt};
use qtsos_chain::Chain;
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use qtsos_protocol::{safe_rlp as r, shieldbft::ExtraData, Address, ChainSpec, B256, U256};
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
fn seal(chain: &mut Chain, transactions: Vec<Vec<u8>>) {
    let keys = common::keys(5);
    let block = chain
        .build_proposal(
            common::address(&keys[0]),
            0,
            chain.head().timestamp + 3,
            None,
            transactions,
        )
        .unwrap();
    let header = common::sign(&block.header, &keys[..4]);
    chain
        .import(
            &qtsos_chain::replace_round(
                &block,
                0,
                ExtraData::decode(&header.extra_data).unwrap().seals,
            )
            .unwrap(),
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn block_receipts_and_transaction_indices_match_all_london_envelopes_and_logs() {
    let root = tempfile::tempdir().unwrap();
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let logger = Address::with_last_byte(0x71);
    let reverter = Address::with_last_byte(0x72);
    let spec = ChainSpec::from_json(&common::genesis_json(
        &keys,
        json!({
            sender.to_string():{"balance":"1000000000000000000"},
            logger.to_string():{"code":"0x6001600052600160206000a100"},
            reverter.to_string():{"code":"0x60006000fd"}
        }),
        3,
    ))
    .unwrap();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    let mut txs = Vec::new();
    for (nonce, kind, to, input) in [
        (0, 0, Some(Address::with_last_byte(0x50)), vec![]),
        (1, 1, Some(logger), vec![]),
        (2, 2, Some(reverter), vec![]),
        (
            3,
            0,
            None,
            hex::decode("6001600c60003960016000f300").unwrap(),
        ),
        (4, 0, Some(logger), vec![]),
        (5, 1, None, vec![0xfe]),
    ] {
        let mut fields = match kind {
            0 => vec![
                r::number(nonce),
                r::number(2_000_000_000),
                r::number(100000),
            ],
            1 => vec![
                r::number(88868),
                r::number(nonce),
                r::number(2_000_000_000),
                r::number(100000),
            ],
            _ => vec![
                r::number(88868),
                r::number(nonce),
                r::number(1_000_000_000),
                r::number(3_000_000_000),
                r::number(100000),
            ],
        };
        fields.extend([
            r::bytes(&to.map(|a| a.to_vec()).unwrap_or_default()),
            r::number(0),
            r::bytes(&input),
        ]);
        if kind != 0 {
            fields.push(r::list(&[]));
        }
        txs.push(executed::sign_transaction(
            kind,
            fields,
            &keys[0],
            Some(88868),
        ));
    }
    seal(&mut chain, txs.clone());
    let hash = chain.head().hash().unwrap();
    let gas = chain.head().gas_used;
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec.clone())
        .await
        .unwrap();
    let receipts = rpc(&node, "eth_getBlockReceipts", json!(["0x1"])).await;
    let receipts = receipts["result"].as_array().unwrap();
    assert_eq!(receipts.len(), 6);
    let block = rpc(&node, "eth_getBlockByNumber", json!(["0x1", true])).await;
    let mut total = U256::ZERO;
    for (index, raw) in txs.iter().enumerate() {
        let receipt = rpc(
            &node,
            "eth_getTransactionReceipt",
            json!([qtsos_protocol::keccak256(raw)]),
        )
        .await;
        assert_eq!(receipts[index], receipt["result"]);
        assert_eq!(
            receipts[index]["status"],
            if matches!(index, 2 | 5) { "0x0" } else { "0x1" }
        );
        assert_eq!(
            receipts[index]["transactionIndex"],
            json!(format!("0x{index:x}"))
        );
        assert_eq!(receipts[index]["blockHash"], json!(hash));
        total += U256::from_str_radix(
            receipts[index]["gasUsed"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        assert_eq!(
            receipts[index]["cumulativeGasUsed"],
            json!(format!("{total:#x}"))
        );
        let tx = rpc(
            &node,
            "eth_getTransactionByHash",
            json!([qtsos_protocol::keccak256(raw)]),
        )
        .await;
        assert_eq!(tx["result"], block["result"]["transactions"][index]);
        for (method, selector) in [
            ("eth_getTransactionByBlockHashAndIndex", json!(hash)),
            ("eth_getTransactionByBlockNumberAndIndex", json!("0x1")),
        ] {
            assert_eq!(
                rpc(&node, method, json!([selector, format!("0x{index:x}")])).await["result"],
                tx["result"]
            );
        }
    }
    assert_eq!(total, U256::from(gas));
    assert_eq!(receipts[1]["logs"][0]["logIndex"], "0x0");
    assert_eq!(receipts[4]["logs"][0]["logIndex"], "0x1");
    assert!(!receipts[3]["contractAddress"].is_null());
    assert!(!receipts[5]["contractAddress"].is_null());
    for selector in [
        json!(hash),
        json!({"blockHash":hash,"requireCanonical":true}),
        json!({"blockNumber":"0x1"}),
        json!("latest"),
        json!("safe"),
        json!("finalized"),
    ] {
        assert_eq!(
            rpc(&node, "eth_getBlockReceipts", json!([selector])).await["result"],
            json!(receipts)
        );
    }
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!(["earliest"])).await["result"],
        json!([])
    );
    for selector in [
        json!("0x2"),
        json!(B256::ZERO),
        json!({"blockHash":B256::ZERO}),
    ] {
        assert!(rpc(&node, "eth_getBlockReceipts", json!([selector])).await["result"].is_null());
    }
    for index in [json!("0x6"), json!(format!("{:#x}", U256::MAX))] {
        assert!(rpc(
            &node,
            "eth_getTransactionByBlockNumberAndIndex",
            json!(["latest", index])
        )
        .await["result"]
            .is_null());
    }
    for method in [
        "eth_getTransactionByBlockNumberAndIndex",
        "eth_getTransactionByBlockHashAndIndex",
    ] {
        let selector = if method.contains("Hash") {
            json!(hash)
        } else {
            json!("0x1")
        };
        for index in [
            json!("0x00"),
            json!("0x"),
            json!("-1"),
            json!(0),
            json!(null),
        ] {
            assert_eq!(
                rpc(&node, method, json!([selector, index])).await["error"]["code"],
                -32602
            );
        }
        assert_eq!(
            rpc(&node, method, json!([selector])).await["error"]["code"],
            -32602
        );
        assert_eq!(
            rpc(&node, method, json!([selector, "0x0", true])).await["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!(["pending"])).await["error"]["code"],
        -32001
    );
    assert_eq!(
        rpc(
            &node,
            "eth_getTransactionByBlockNumberAndIndex",
            json!(["pending", "0x0"])
        )
        .await["error"]["code"],
        -32001
    );
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!([])).await["error"]["code"],
        -32602
    );
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!(["0x1", false])).await["error"]["code"],
        -32602
    );
    for (method, selector) in [
        ("eth_getTransactionByBlockHashAndIndex", json!(B256::ZERO)),
        ("eth_getTransactionByBlockNumberAndIndex", json!("0x2")),
    ] {
        let result = rpc(&node, method, json!([selector, "0x0"])).await;
        assert!(result.get("error").is_none());
        assert_eq!(result["result"], Value::Null);
    }
    node.shutdown().await.unwrap();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    seal(&mut chain, vec![]);
    chain.prune_state().unwrap();
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!(["0x2"])).await["result"],
        json!([])
    );
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!(["latest"])).await["result"],
        json!([])
    );
    assert_eq!(
        rpc(
            &node,
            "eth_getTransactionByBlockNumberAndIndex",
            json!(["0x2", "0x0"])
        )
        .await["result"],
        Value::Null
    );
    assert_eq!(
        rpc(&node, "eth_getBlockReceipts", json!(["0x1"])).await["result"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proof_rpc_authenticates_retained_roots_selectors_absence_and_websocket_batch() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec();
    let contract = fixture::contract();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    chain.configure_state_history(4).unwrap();
    for n in 0..3 {
        fixture::append(&mut chain, n, (n + 1) * 11);
    }
    chain.prune_state().unwrap();
    let headers = (0..=3)
        .map(|n| chain.block(n).unwrap().header)
        .collect::<Vec<_>>();
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec.clone())
        .await
        .unwrap();
    for (height, header) in headers.iter().enumerate() {
        for selector in [
            json!(format!("0x{height:x}")),
            json!({"blockNumber":format!("0x{height:x}")}),
            json!({"blockHash":header.hash().unwrap(),"requireCanonical":true}),
        ] {
            for who in [
                contract,
                common::address(&common::keys(5)[0]),
                Address::with_last_byte(0x99),
            ] {
                let response = rpc(
                    &node,
                    "eth_getProof",
                    json!([
                        who,
                        [
                            "0x0",
                            "0x01",
                            format!("0x{}", "00".repeat(32)),
                            format!("{:#x}", U256::MAX)
                        ],
                        selector
                    ]),
                )
                .await;
                let proof = &response["result"];
                reference::assert_rpc_proof(header.state_root, who, proof);
                assert_eq!(proof["storageProof"].as_array().unwrap().len(), 4);
                assert_eq!(proof["storageProof"][0], proof["storageProof"][2]);
                assert_eq!(
                    proof["balance"],
                    rpc(&node, "eth_getBalance", json!([who, selector])).await["result"]
                );
            }
        }
    }
    for selector in [json!("latest"), json!("safe"), json!("finalized")] {
        let result = rpc(&node, "eth_getProof", json!([contract, [], selector])).await;
        reference::assert_rpc_proof(headers[3].state_root, contract, &result["result"]);
    }
    reference::assert_rpc_proof(
        headers[3].state_root,
        contract,
        &rpc(&node, "eth_getProof", json!([contract, []])).await["result"],
    );
    reference::assert_rpc_proof(
        headers[0].state_root,
        contract,
        &rpc(&node, "eth_getProof", json!([contract, [], "earliest"])).await["result"],
    );
    for key in [
        json!("0x"),
        json!("0xgg"),
        json!(format!("0x{}", "1".repeat(65))),
        json!("-1"),
        json!(null),
        json!(3),
    ] {
        assert_eq!(
            rpc(&node, "eth_getProof", json!([contract, [key]])).await["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        rpc(&node, "eth_getProof", json!([contract, vec!["0x0"; 257]])).await["error"]["code"],
        -32005
    );
    assert!(
        rpc(&node, "eth_getProof", json!([contract, vec!["0x0"; 256]]))
            .await
            .get("result")
            .is_some()
    );
    for selector in [
        json!("pending"),
        json!("0x4"),
        json!({"blockHash":B256::ZERO}),
    ] {
        assert_eq!(
            rpc(&node, "eth_getProof", json!([contract, [], selector])).await["error"]["code"],
            -32001
        );
    }
    assert_eq!(
        rpc(&node, "eth_getProof", json!([contract, [], "0x1", {}])).await["error"]["code"],
        -32602
    );
    assert_eq!(
        rpc(
            &node,
            "eth_getProof",
            json!([contract,[],{"blockHash":headers[1].hash().unwrap(),"blockNumber":"0x1"}])
        )
        .await["error"]["code"],
        -32602
    );
    let (mut ws, _) = connect_async(format!("ws://{}/ws", node.http_addr))
        .await
        .unwrap();
    let calls = [
        ("eth_getProof", json!([contract, ["0x0"], "0x1"])),
        ("eth_getBlockReceipts", json!(["0x1"])),
        (
            "eth_getTransactionByBlockNumberAndIndex",
            json!(["0x1", "0x0"]),
        ),
        (
            "eth_getTransactionByBlockHashAndIndex",
            json!([headers[1].hash().unwrap(), "0x0"]),
        ),
    ];
    let batch=calls.iter().enumerate().map(|(id,(method,params))|json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).collect::<Vec<_>>();
    ws.send(Message::Text(json!(batch).to_string().into()))
        .await
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let responses: Vec<Value> = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(responses.len(), 4);
    for response in &responses {
        let id = response["id"].as_u64().unwrap() as usize;
        let mut expected = rpc(&node, calls[id].0, calls[id].1.clone()).await;
        expected["id"] = json!(id);
        assert_eq!(*response, expected);
    }
    ws.close(None).await.unwrap();
    node.shutdown().await.unwrap();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    chain.configure_state_history(1).unwrap();
    chain.prune_state().unwrap();
    drop(chain);
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    assert_eq!(
        rpc(&node, "eth_getProof", json!([contract, [], "0x1"])).await["error"]["code"],
        -32001
    );
    assert!(
        !rpc(&node, "eth_getBlockReceipts", json!(["0x1"])).await["result"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!rpc(
        &node,
        "eth_getTransactionByBlockNumberAndIndex",
        json!(["0x1", "0x0"])
    )
    .await["result"]
        .is_null());
    reference::assert_rpc_proof(
        headers[3].state_root,
        contract,
        &rpc(&node, "eth_getProof", json!([contract, ["0x0"]])).await["result"],
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_proof_rejects_missing_required_storage_while_account_only_proof_remains_valid() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec();
    let contract = fixture::contract();
    let chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    let storage = chain.account_info(contract).unwrap().unwrap().storage_root;
    let state_root = chain.head().state_root;
    drop(chain);
    let db = rocksdb::DB::open_default(root.path().join("chain/chain.db")).unwrap();
    let mut key = vec![b'n'];
    key.extend(storage.as_slice());
    db.delete(key).unwrap();
    drop(db);
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    let result = rpc(&node, "eth_getProof", json!([contract, ["0x0"]])).await;
    assert_eq!(result["error"]["code"], -32000);
    assert!(result.get("result").is_none());
    reference::assert_rpc_proof(
        state_root,
        contract,
        &rpc(&node, "eth_getProof", json!([contract, []])).await["result"],
    );
    node.shutdown().await.unwrap();
}
