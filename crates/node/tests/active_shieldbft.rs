#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use qtsos_node::{
    consensus::ValidatorConfig,
    runtime::{RunningNode, RuntimeConfig},
    wallet,
};
use qtsos_protocol::{shieldbft::ExtraData, Address, ChainSpec};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{Duration, Instant},
};
fn spec(keys: &[k256::ecdsa::SigningKey]) -> ChainSpec {
    let alloc = keys
        .iter()
        .map(|key| {
            (
                common::address(key).to_string(),
                json!({"balance":"1000000000000000000000000"}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let mut genesis: Value =
        serde_json::from_slice(&common::genesis_json(keys, Value::Object(alloc), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    genesis["config"]["qbft"]["blockperiodseconds"] = json!(1);
    genesis["config"]["qbft"]["requesttimeoutseconds"] = json!(1);
    ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap()
}
fn config(root: &Path, key: &k256::ecdsa::SigningKey, peers: Vec<String>) -> RuntimeConfig {
    let keystore = root.join("validator.json");
    let password = root.join("password");
    if !keystore.exists() {
        wallet::write_private(&password, b"public-isolated-test-password").unwrap();
        wallet::create(
            &keystore,
            b"public-isolated-test-password",
            Some(secp256k1::SecretKey::from_slice(&key.to_bytes()).unwrap()),
        )
        .unwrap();
    }
    let mut config = RuntimeConfig::new(root.join("network"), root.join("chain"), 188868);
    config.p2p_listen = "127.0.0.1:0".parse().unwrap();
    config.http_listen = "127.0.0.1:0".parse().unwrap();
    config.validator = Some(ValidatorConfig {
        keystore,
        password_file: password,
        vote_rpc: true,
    });
    config.peers = peers.into_iter().map(|p| p.parse().unwrap()).collect();
    config
}
async fn response(node: &RunningNode, method: &str, params: Value) -> Value {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .post(format!("http://{}", node.http_addr))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}
async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
    let r = response(node, method, params).await;
    assert!(r.get("error").is_none(), "{method}: {r}");
    r["result"].clone()
}
async fn head(node: &RunningNode) -> u64 {
    u64::from_str_radix(
        rpc(node, "eth_blockNumber", json!([]))
            .await
            .as_str()
            .unwrap()
            .trim_start_matches("0x"),
        16,
    )
    .unwrap()
}
async fn wait_head(node: &RunningNode, target: u64) {
    let end = Instant::now() + Duration::from_secs(35);
    while head(node).await < target {
        assert!(
            Instant::now() < end,
            "QBFT stalled: {}",
            rpc(node, "qtsos_status", json!([])).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn single_validator_builds_executes_and_commits_signed_transactions() {
    let keys = common::keys(1);
    let spec = spec(&keys);
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path(), &keys[0], vec![]), spec.clone())
        .await
        .unwrap();
    wait_head(&node, 1).await;
    assert!(node.validator_signing().unwrap());
    let key = secp256k1::SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    let recipient = Address::with_last_byte(0x50);
    let signed=wallet::sign_transaction(&json!({"type":2,"chainId":188868,"nonce":0,"gas":21000,"maxFeePerGas":3_000_000_000u64,"maxPriorityFeePerGas":1_000_000_000,"to":recipient,"value":123}),&key).unwrap();
    assert_eq!(
        rpc(&node, "eth_sendRawTransaction", json!([signed["raw"]])).await,
        signed["hash"]
    );
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let receipt = rpc(&node, "eth_getTransactionReceipt", json!([signed["hash"]])).await;
        if !receipt.is_null() {
            assert_eq!(receipt["status"], "0x1");
            break;
        }
        assert!(Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        rpc(&node, "eth_getBalance", json!([recipient, "latest"])).await,
        "0x7b"
    );
    assert_eq!(
        response(
            &node,
            "qbft_proposeValidatorVote",
            json!([common::address(&keys[0]), false])
        )
        .await["error"]["code"],
        -32000
    );
    node.shutdown().await.unwrap();
    let chain = qtsos_chain::Chain::open(root.path().join("chain"), spec).unwrap();
    assert_eq!(chain.audit().unwrap()["fullStateRebuild"], true);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn active_votes_add_and_remove_a_validator_and_persist_over_restart() {
    let initial = common::keys(1);
    let expanded = common::keys(2);
    let second = expanded
        .iter()
        .find(|key| common::address(key) != common::address(&initial[0]))
        .unwrap();
    let spec = spec(&initial);
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let first = RunningNode::start(config(a.path(), &initial[0], vec![]), spec.clone())
        .await
        .unwrap();
    wait_head(&first, 1).await;
    let joining = RunningNode::start(
        config(b.path(), second, vec![first.enode.clone()]),
        spec.clone(),
    )
    .await
    .unwrap();
    wait_head(&joining, 1).await;
    assert!(!joining.validator_signing().unwrap());
    let address = common::address(second);
    assert_eq!(
        rpc(&first, "qbft_proposeValidatorVote", json!([address, true])).await,
        true
    );
    let target = head(&first).await + 4;
    wait_head(&first, target).await;
    wait_head(&joining, target).await;
    assert!(joining.validator_signing().unwrap());
    assert_eq!(
        rpc(
            &first,
            "qbft_getValidatorsByBlockNumber",
            json!(["pending"])
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        2
    );
    assert_eq!(
        rpc(&first, "qbft_getPendingVotes", json!([])).await[address.to_string().to_lowercase()],
        true
    );
    joining.shutdown().await.unwrap();
    let rejoined = RunningNode::start(
        config(b.path(), second, vec![first.enode.clone()]),
        spec.clone(),
    )
    .await
    .unwrap();
    let target = head(&first).await + 2;
    wait_head(&first, target).await;
    wait_head(&rejoined, target).await;
    assert_eq!(
        rpc(&first, "qbft_proposeValidatorVote", json!([address, false])).await,
        true
    );
    assert_eq!(
        rpc(
            &rejoined,
            "qbft_proposeValidatorVote",
            json!([address, false])
        )
        .await,
        true
    );
    let target = head(&first).await + 4;
    wait_head(&first, target).await;
    wait_head(&rejoined, target).await;
    assert_eq!(
        rpc(
            &first,
            "qbft_getValidatorsByBlockNumber",
            json!(["pending"])
        )
        .await,
        json!([common::address(&initial[0])])
    );
    assert!(!rejoined.validator_signing().unwrap());
    assert_eq!(
        rpc(&first, "qbft_discardValidatorVote", json!([address])).await,
        true
    );
    assert_eq!(
        rpc(&first, "qbft_getPendingVotes", json!([])).await,
        json!({})
    );
    rejoined.shutdown().await.unwrap();
    first.shutdown().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_validator_quorum_changes_round_for_an_offline_proposer_then_stalls_below_quorum() {
    let keys = common::keys(5);
    let spec = spec(&keys);
    let roots = (0..4)
        .map(|_| tempfile::tempdir().unwrap())
        .collect::<Vec<_>>();
    let mut nodes = Vec::new();
    // The sorted first validator is the genesis round-0 proposer and deliberately stays offline.
    for (root, key) in roots.iter().zip(&keys[1..]) {
        let peers = nodes
            .iter()
            .map(|node: &RunningNode| node.enode.clone())
            .collect();
        nodes.push(
            RunningNode::start(config(root.path(), key, peers), spec.clone())
                .await
                .unwrap(),
        );
    }
    for node in &nodes {
        wait_head(node, 3).await;
    }
    let first = rpc(&nodes[0], "eth_getBlockByNumber", json!(["0x1", false])).await;
    let extra = ExtraData::decode(
        &qtsos_protocol::decode_hex(first["extraData"].as_str().unwrap(), 1024 * 1024).unwrap(),
    )
    .unwrap();
    assert!(extra.round > 0);
    assert_eq!(extra.seals.len(), 4);
    let reference = rpc(&nodes[0], "eth_getBlockByNumber", json!(["0x3", false])).await;
    for node in &nodes[1..] {
        assert_eq!(
            rpc(node, "eth_getBlockByNumber", json!(["0x3", false])).await["hash"],
            reference["hash"]
        );
    }
    nodes.pop().unwrap().shutdown().await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let frozen = head(&nodes[0]).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    for node in &nodes {
        assert_eq!(
            head(node).await,
            frozen,
            "fewer than four of five validators must not commit"
        );
    }
    while let Some(node) = nodes.pop() {
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vote_administration_refuses_a_public_http_listener() {
    let keys = common::keys(1);
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path(), &keys[0], vec![]);
    cfg.http_listen = "0.0.0.0:0".parse().unwrap();
    match RunningNode::start(cfg, spec(&keys)).await {
        Ok(_) => panic!("public vote administration should be rejected"),
        Err(e) => assert!(e.to_string().contains("loopback")),
    }
}
