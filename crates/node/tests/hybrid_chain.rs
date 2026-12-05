#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/hybrid_chain.rs"]
mod fixture;
use futures::{SinkExt, StreamExt};
use qtsos_chain::{replace_round, Chain};
use qtsos_node::{
    pool::{PoolConfig, TransactionPool},
    runtime::{RunningNode, RuntimeConfig},
    wallet,
};
use qtsos_protocol::{auth::*, keccak256, shieldbft::ExtraData};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[test]
fn witness_pool_crash_child() {
    if let Ok(path) = std::env::var("QTS_HYBRID_POOL_CHILD") {
        let path = Path::new(&path);
        let spec = fixture::spec(1);
        let chain = Chain::open(path.join("chain"), spec.clone()).unwrap();
        let mut pool =
            TransactionPool::open(PoolConfig::default(), path.join("pool"), &chain).unwrap();
        let raw = fixture::raw(1, 1, fixture::recipient(), vec![], 2_000_000_000);
        let e = fixture::envelope(&spec, 1, 1, 0, 100, raw, &fixture::pq(11));
        pool.insert_hybrid(e, &chain).unwrap();
        std::process::exit(0); // Intentionally skip Rust destructors after synchronous WAL admission.
    }
}
#[test]
fn witness_pool_recovers_atomic_records_preserves_admission_time_and_discards_rotated_keys() {
    let root = tempfile::tempdir().unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "witness_pool_crash_child", "--nocapture"])
        .env("QTS_HYBRID_POOL_CHILD", root.path())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let spec = fixture::spec(1);
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    let raw = fixture::raw(1, 1, fixture::recipient(), vec![], 2_000_000_000);
    let hash = keccak256(&raw);
    let mut pool =
        TransactionPool::open(PoolConfig::default(), root.path().join("pool"), &chain).unwrap();
    assert!(pool.get(hash).unwrap().hybrid.is_some());
    assert_eq!(pool.status(&chain).unwrap().queued, 1);
    assert!(pool.status(&chain).unwrap().bytes > raw.len() + 3309);
    drop(pool);
    let db = rocksdb::DB::open_default(root.path().join("pool/transactions")).unwrap();
    let mut key = vec![b't'];
    key.extend(hash.as_slice());
    let before = db.get(&key).unwrap().unwrap()[..8].to_vec();
    drop(db);
    pool = TransactionPool::open(PoolConfig::default(), root.path().join("pool"), &chain).unwrap();
    let refresh = fixture::envelope(&spec, 1, 1, 0, 200, raw.clone(), &fixture::pq(11));
    assert!(!pool.insert_hybrid(refresh, &chain).unwrap().1);
    drop(pool);
    let db = rocksdb::DB::open_default(root.path().join("pool/transactions")).unwrap();
    assert_eq!(&db.get(&key).unwrap().unwrap()[..8], before);
    drop(db);
    pool = TransactionPool::open(PoolConfig::default(), root.path().join("pool"), &chain).unwrap();
    assert_eq!(
        pool.get(hash).unwrap().hybrid.as_ref().unwrap().valid_until,
        200
    );
    let binding = fixture::binding(&spec, 1, 2, 2, &fixture::pq(13), Some(&fixture::pq(11)));
    let reg = fixture::raw(
        1,
        0,
        REGISTRY_ADDRESS,
        registration_input(&binding).unwrap(),
        2_000_000_000,
    );
    let proof = fixture::envelope(&spec, 1, 1, 0, 100, reg.clone(), &fixture::pq(11));
    let block = chain
        .build_proposal_authenticated(fixture::address(1), 0, 1, None, vec![reg], vec![proof])
        .unwrap();
    let signed = common::sign(&block.header, &common::keys(1));
    chain
        .import(
            &replace_round(
                &block,
                0,
                ExtraData::decode(&signed.extra_data).unwrap().seals,
            )
            .unwrap(),
        )
        .unwrap();
    pool.revalidate(&chain).unwrap();
    assert!(pool.get(hash).is_none());
    drop(pool);
    let db = rocksdb::DB::open_default(root.path().join("pool/transactions")).unwrap();
    let mut orphan = vec![b'w'];
    orphan.extend(hash.as_slice());
    db.put(orphan, vec![1; 3309]).unwrap();
    drop(db);
    assert!(
        TransactionPool::open(PoolConfig::default(), root.path().join("pool"), &chain).is_err()
    );
}
fn config(root: &Path) -> RuntimeConfig {
    let mut c = RuntimeConfig::new(root.join("network"), root.join("chain"), 188869);
    c.p2p_listen = "127.0.0.1:0".parse().unwrap();
    c.http_listen = "127.0.0.1:0".parse().unwrap();
    c
}
async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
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
async fn active_local_validator_enforces_rpc_witnesses_and_native_peer_reexecutes_committed_headers(
) {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let spec = fixture::spec(1);
    let key = a.path().join("validator.json");
    let pass = a.path().join("password");
    wallet::write_private(&pass, b"public-hybrid-chain-test-password\n").unwrap();
    wallet::create(
        &key,
        b"public-hybrid-chain-test-password",
        Some(secp256k1::SecretKey::from_slice(&[1; 32]).unwrap()),
    )
    .unwrap();
    let mut cfg = config(a.path());
    cfg.validator = Some(qtsos_node::consensus::ValidatorConfig {
        keystore: key,
        password_file: pass,
        vote_rpc: false,
    });
    let validator = RunningNode::start(cfg, spec.clone()).await.unwrap();
    let mut cfg = config(b.path());
    cfg.peers.push(validator.enode.parse().unwrap());
    let reader = RunningNode::start(cfg, spec.clone()).await.unwrap();
    let raw = fixture::raw(1, 0, fixture::recipient(), vec![], 2_000_000_000);
    let hash = keccak256(&raw);
    let e = fixture::envelope(&spec, 1, 1, 0, 10000, raw.clone(), &fixture::pq(11));
    let encoded = format!("0x{}", hex::encode(e.encode().unwrap()));
    assert!(rpc(
        &validator,
        "eth_sendRawTransaction",
        json!([format!("0x{}", hex::encode(&raw))])
    )
    .await
    .get("error")
    .is_some());
    let mut bad = e.clone();
    bad.pq_signature[0] ^= 1;
    assert!(rpc(
        &validator,
        "qtsos_sendHybridTransaction",
        json!([format!("0x{}", hex::encode(bad.encode().unwrap()))])
    )
    .await
    .get("error")
    .is_some());
    assert_eq!(
        rpc(&validator, "qtsos_sendHybridTransaction", json!([encoded])).await["result"],
        json!(hash)
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let receipt = loop {
        let v = rpc(&validator, "eth_getTransactionReceipt", json!([hash])).await["result"].clone();
        if !v.is_null() {
            break v;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(receipt["status"], "0x1");
    let height = receipt["blockNumber"].clone();
    loop {
        let v = rpc(&reader, "eth_getBlockByNumber", json!([height, false])).await;
        if v["result"]["hash"] == receipt["blockHash"] {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let block = rpc(&reader, "eth_getBlockByNumber", json!([height, false])).await;
    let extra = ExtraData::decode(
        &hex::decode(
            block["result"]["extraData"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        BlockAuthentication::decode(extra.hybrid.as_ref().unwrap())
            .unwrap()
            .witnesses
            .len(),
        1
    );
    let state = rpc(
        &reader,
        "qtsos_getHybridState",
        json!([fixture::address(1)]),
    )
    .await;
    assert_eq!(state["result"]["key"]["epoch"], 1);
    assert_eq!(state["result"]["transactionsRequiredNextBlock"], true);
    assert_eq!(state["result"]["consensusPostQuantum"], false);
    let (mut ws, _) = connect_async(format!("ws://{}/ws", reader.http_addr))
        .await
        .unwrap();
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":1,"method":"qtsos_getHybridState","params":[]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let v: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(v["result"]["registryRoot"], state["result"]["registryRoot"]);
    ws.close(None).await.unwrap();
    reader.shutdown().await.unwrap();
    validator.shutdown().await.unwrap();
    for root in [a.path(), b.path()] {
        let chain = Chain::open(root.join("chain"), spec.clone()).unwrap();
        chain.audit().unwrap();
    }
}
#[tokio::test]
async fn experimental_profile_refuses_public_listeners_and_legacy_profile_has_no_auth_downgrade() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = config(root.path());
    cfg.http_listen = "0.0.0.0:0".parse().unwrap();
    assert!(RunningNode::start(cfg, fixture::spec(1))
        .await
        .err()
        .unwrap()
        .to_string()
        .contains("loopback"));
    let spec = qtsos_protocol::ChainSpec::from_json(&common::genesis_json(
        &common::keys(1),
        json!({fixture::address(1).to_string():{"balance":"1000000000000000000000000"}}),
        3,
    ))
    .unwrap();
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    assert!(rpc(&node, "qtsos_getHybridState", json!([]))
        .await
        .get("error")
        .is_some());
    node.shutdown().await.unwrap();
}
