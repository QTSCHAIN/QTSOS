#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use qtsos_protocol::ChainSpec;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
fn config(root: &Path) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(root.join("network"), root.join("chain"), 188868);
    config.http_listen = "127.0.0.1:0".parse().unwrap();
    config.p2p_listen = "127.0.0.1:0".parse().unwrap();
    config
}
fn spec() -> ChainSpec {
    let mut genesis: Value =
        serde_json::from_slice(&common::genesis_json(&common::keys(5), json!({}), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap()
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap()
}
async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
    client()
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
async fn isolated_observer_is_live_but_does_not_claim_sync_or_validator_readiness() {
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path()), spec())
        .await
        .unwrap();
    let base = format!("http://{}", node.http_addr);
    let live = client()
        .get(format!("{base}/health/live"))
        .send()
        .await
        .unwrap();
    assert_eq!(live.status().as_u16(), 200);
    assert_eq!(live.json::<Value>().await.unwrap()["live"], true);
    let ready = client()
        .get(format!("{base}/health/ready"))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status().as_u16(), 503);
    let health: Value = ready.json().await.unwrap();
    assert_eq!(health["rpc"]["ready"], true);
    assert_eq!(health["sync"]["ready"], false);
    assert!(health["sync"]["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("no_peer_tip")));
    assert_eq!(health["validator"]["configured"], false);
    assert_eq!(health["validator"]["ready"], false);
    let response = rpc(&node, "qtsos_health", json!([])).await;
    assert_eq!(response["result"]["chainId"], 188868);
    assert_eq!(response["result"]["sync"]["ready"], false);
    let metrics = client()
        .get(format!("{base}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics.status().as_u16(), 200);
    assert!(metrics.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    let metrics = metrics.text().await.unwrap();
    assert!(metrics.contains("qtsos_rpc_ready 1\n"));
    assert!(metrics.contains("qtsos_sync_ready 0\n"));
    assert!(metrics.contains("qtsos_validator_ready 0\n"));
    assert!(metrics.contains("qtsos_head_number 0\n"));
    node.shutdown().await.unwrap();
}

fn singleton_genesis() -> Vec<u8> {
    let keys = common::keys(1);
    let mut value: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({common::address(&keys[0]).to_string():{"balance":"1000000000000000000000000"}}),
        30000,
    ))
    .unwrap();
    value["config"]["chainId"] = json!(188868);
    value["config"]["qbft"]["blockperiodseconds"] = json!(1);
    value["config"]["qbft"]["requesttimeoutseconds"] = json!(1);
    serde_json::to_vec(&value).unwrap()
}
async fn validator(root: &Path) -> RunningNode {
    use qtsos_node::{consensus::ValidatorConfig, wallet};
    let keys = common::keys(1);
    let keystore = root.join("validator.json");
    let password_file = root.join("password");
    wallet::write_private(&password_file, b"public-local-health-test").unwrap();
    wallet::create(
        &keystore,
        b"public-local-health-test",
        Some(secp256k1::SecretKey::from_slice(&keys[0].to_bytes()).unwrap()),
    )
    .unwrap();
    let mut cfg = config(root);
    cfg.validator = Some(ValidatorConfig {
        keystore,
        password_file,
        vote_rpc: false,
    });
    RunningNode::start(cfg, ChainSpec::from_json(&singleton_genesis()).unwrap())
        .await
        .unwrap()
}
async fn wait_ready(node: &RunningNode, component: &str) -> Value {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let response = rpc(node, "qtsos_health", json!([])).await;
        assert!(response.get("error").is_none(), "{response}");
        let health = response["result"].clone();
        if health[component]["ready"] == true {
            return health;
        }
        assert!(tokio::time::Instant::now() < end, "{health}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preflight_checks_reference_identity_checkpoint_membership_and_signer_phase() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let source = validator(a.path()).await;
    wait_ready(&source, "validator").await;
    let mut cfg = config(b.path());
    cfg.peers.push(source.enode.parse().unwrap());
    let node = RunningNode::start(cfg, ChainSpec::from_json(&singleton_genesis()).unwrap())
        .await
        .unwrap();
    wait_ready(&node, "sync").await;
    let genesis =
        rpc(&source, "eth_getBlockByNumber", json!(["0x0", false])).await["result"].clone();
    let address = common::address(&common::keys(1)[0]);
    let request = json!({"chainId":188868,"networkId":188868,"genesisHash":genesis["hash"],"validator":address,
        "phase":"warmup","rules":{"profile":"london-qbft-header-v1","blockPeriodSeconds":1,"requestTimeoutSeconds":1,"epochLength":30000,"contractSizeLimit":2147483647u64,"miningBeneficiary":"0x0000000000000000000000000000000000001000"},"checkpoint":{"number":0,"hash":genesis["hash"],"stateRoot":genesis["stateRoot"]}});
    let first = rpc(&node, "qtsos_preflight", json!([request])).await;
    assert!(first.get("error").is_none(), "{first}");
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let report = rpc(&node, "qtsos_preflight", json!([request])).await["result"].clone();
        if report["eligible"] == true {
            assert_eq!(report["phase"], "warmup");
            assert_eq!(report["health"]["validator"]["configured"], false);
            assert_eq!(report["oldInstanceExclusivity"], "external");
            break;
        }
        assert!(tokio::time::Instant::now() < end, "{report}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let active_warmup = rpc(&source, "qtsos_preflight", json!([request])).await["result"].clone();
    assert_eq!(active_warmup["eligible"], false);
    assert!(active_warmup["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("warmup_validator_configured")));
    for (field, wrong, reason) in [
        ("chainId", json!(1), "chain_id_mismatch"),
        ("networkId", json!(1), "network_id_mismatch"),
        (
            "genesisHash",
            json!(qtsos_protocol::B256::ZERO),
            "genesis_mismatch",
        ),
        (
            "validator",
            json!(qtsos_protocol::Address::ZERO),
            "validator_not_authorized",
        ),
    ] {
        let mut bad = request.clone();
        bad[field] = wrong;
        let report = rpc(&node, "qtsos_preflight", json!([bad])).await["result"].clone();
        assert_eq!(report["eligible"], false);
        assert!(
            report["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!(reason)),
            "{report}"
        );
    }
    let mut wrong_rules = request.clone();
    wrong_rules["rules"]["blockPeriodSeconds"] = json!(3);
    let report = rpc(&node, "qtsos_preflight", json!([wrong_rules])).await["result"].clone();
    assert_eq!(report["eligible"], false);
    assert!(report["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("rules_mismatch")));
    let mut bad = request.clone();
    bad["checkpoint"]["hash"] = json!(qtsos_protocol::B256::ZERO);
    let report = rpc(&node, "qtsos_preflight", json!([bad])).await["result"].clone();
    assert_eq!(report["eligible"], false);
    assert!(report["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("checkpoint_mismatch")));
    let mut active = request.clone();
    active["phase"] = json!("validator");
    let report = rpc(&node, "qtsos_preflight", json!([active])).await["result"].clone();
    assert_eq!(report["eligible"], false);
    assert!(report["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("validator_not_configured")));
    active["requireIndependentSigner"] = json!(true);
    let report = rpc(&source, "qtsos_preflight", json!([active])).await["result"].clone();
    assert_eq!(report["eligible"], false);
    assert!(report["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("independent_signer_required")));
    assert_eq!(
        rpc(&node, "qtsos_preflight", json!([{}])).await["error"]["code"],
        -32602
    );
    node.shutdown().await.unwrap();
    source.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn doctor_cli_uses_the_reference_checkpoint_and_exits_nonzero_for_an_ineligible_phase() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let source = validator(a.path()).await;
    wait_ready(&source, "validator").await;
    let mut cfg = config(b.path());
    cfg.peers.push(source.enode.parse().unwrap());
    let node = RunningNode::start(cfg, ChainSpec::from_json(&singleton_genesis()).unwrap())
        .await
        .unwrap();
    wait_ready(&node, "sync").await;
    let genesis = b.path().join("genesis.json");
    std::fs::write(&genesis, singleton_genesis()).unwrap();
    let args = vec![
        "doctor".to_owned(),
        "--rpc".into(),
        format!("http://{}", node.http_addr),
        "--reference-rpc".into(),
        format!("http://{}", source.http_addr),
        "--genesis".into(),
        genesis.to_str().unwrap().into(),
        "--network-id".into(),
        "188868".into(),
        "--validator".into(),
        common::address(&common::keys(1)[0]).to_string(),
        "--checkpoint".into(),
        "0".into(),
        "--phase".into(),
        "warmup".into(),
    ];
    let end = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let args = args.clone();
        let result = tokio::task::spawn_blocking(move || {
            std::process::Command::new(env!("CARGO_BIN_EXE_qtsos"))
                .args(args)
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        if result.status.success() {
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(report["eligible"], true);
            assert_eq!(report["checkpointMatch"], true);
            break;
        }
        assert!(
            tokio::time::Instant::now() < end,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut wrong: Value = serde_json::from_slice(&singleton_genesis()).unwrap();
    wrong["config"]["qbft"]["blockperiodseconds"] = json!(2);
    std::fs::write(&genesis, serde_json::to_vec(&wrong).unwrap()).unwrap();
    let wrong_args = args.clone();
    let result = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args(wrong_args)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(!result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(report["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("rules_mismatch")));
    std::fs::write(&genesis, singleton_genesis()).unwrap();
    let mut bad = args;
    *bad.last_mut().unwrap() = "validator".into();
    let result = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args(bad)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(!result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["eligible"], false);
    assert!(report["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("validator_not_configured")));
    node.shutdown().await.unwrap();
    source.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn liveness_and_metrics_remain_available_when_slow_rpc_bodies_exhaust_admission() {
    use tokio::io::AsyncWriteExt;
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path()), spec())
        .await
        .unwrap();
    let mut slow = Vec::new();
    for _ in 0..8 {
        let mut stream = tokio::net::TcpStream::connect(node.http_addr)
            .await
            .unwrap();
        stream.write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 10000\r\n\r\n{").await.unwrap();
        slow.push(stream);
    }
    let end = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let response = client()
            .post(format!("http://{}/", node.http_addr))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"eth_chainId"}))
            .send()
            .await
            .unwrap();
        if response.status().as_u16() == 429 {
            break;
        }
        assert!(tokio::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let base = format!("http://{}", node.http_addr);
    assert_eq!(
        client()
            .get(format!("{base}/health/live"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    let response = client()
        .get(format!("{base}/health/ready"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
    let health: Value = response.json().await.unwrap();
    assert_eq!(health["rpc"]["ready"], false);
    assert!(
        health["rpc"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("rpc_saturated")),
        "{health}"
    );
    let response = client()
        .get(format!("{base}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(response
        .text()
        .await
        .unwrap()
        .contains("qtsos_rpc_slots_in_use 8\n"));
    drop(slow);
    let end = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let health: Value = client()
            .get(format!("{base}/health/ready"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if health["rpc"]["ready"] == true {
            break;
        }
        assert!(tokio::time::Instant::now() < end, "{health}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    node.shutdown().await.unwrap();
}

async fn metric_samples(node: &RunningNode) -> std::collections::BTreeMap<String, f64> {
    let response = client()
        .get(format!("http://{}/metrics", node.http_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let text = response.text().await.unwrap();
    assert!(text.ends_with('\n'));
    let mut output = std::collections::BTreeMap::new();
    for line in text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (name, value) = line.rsplit_once(' ').unwrap();
        let value: f64 = value.parse().unwrap();
        assert!(value.is_finite());
        assert!(
            output.insert(name.to_owned(), value).is_none(),
            "duplicate metric {name}"
        );
    }
    output
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn metrics_track_actual_admission_rejection_and_websocket_resource_release() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let mut genesis: Value = serde_json::from_slice(&common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"1000000000000000000000000"}}),
        30000,
    ))
    .unwrap();
    genesis["config"]["chainId"] = json!(188868);
    let spec = ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    let (mut ws, _) = connect_async(format!("ws://{}/", node.http_addr))
        .await
        .unwrap();
    ws.send(Message::Text(json!({"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["newPendingTransactions"]}).to_string().into())).await.unwrap();
    let Message::Text(ack) = ws.next().await.unwrap().unwrap() else {
        panic!("expected acknowledgement");
    };
    let id = serde_json::from_str::<Value>(&ack).unwrap()["result"].clone();
    let key = secp256k1::SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    let signed=qtsos_node::wallet::sign_transaction(&json!({"type":0,"chainId":188868,"nonce":0,"gas":21000,"gasPrice":2_000_000_000u64,"to":qtsos_protocol::Address::with_last_byte(50),"value":1}),&key).unwrap();
    for _ in 0..2 {
        assert_eq!(
            rpc(&node, "eth_sendRawTransaction", json!([signed["raw"]])).await["result"],
            signed["hash"]
        );
    }
    assert!(rpc(&node, "eth_sendRawTransaction", json!(["0x00"]))
        .await
        .get("error")
        .is_some());
    let Message::Text(event) = ws.next().await.unwrap().unwrap() else {
        panic!("expected pending event");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&event).unwrap()["params"]["result"],
        signed["hash"]
    );
    let values = metric_samples(&node).await;
    assert_eq!(values["qtsos_transaction_submissions_total"], 3.0);
    assert_eq!(values["qtsos_transaction_submissions_failures_total"], 1.0);
    assert_eq!(values["qtsos_admitted_transactions_total"], 1.0);
    assert_eq!(values["qtsos_pool_pending"], 1.0);
    assert_eq!(values["qtsos_pool_queued"], 0.0);
    assert_eq!(values["qtsos_ws_connections"], 1.0);
    assert_eq!(values["qtsos_ws_subscriptions"], 1.0);
    assert_eq!(values["qtsos_imported_blocks_total"], 0.0);
    let histogram = "qtsos_transaction_submissions_duration_seconds";
    let mut previous = 0.0;
    for bound in ["0.001", "0.01", "0.1", "1", "5", "+Inf"] {
        let value = values[&format!("{histogram}_bucket{{le=\"{bound}\"}}")];
        assert!(value >= previous);
        previous = value;
    }
    assert_eq!(previous, values[&format!("{histogram}_count")]);
    assert_eq!(previous, 3.0);
    ws.send(Message::Text(
        json!({"jsonrpc":"2.0","id":2,"method":"eth_unsubscribe","params":[id]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let Message::Text(ack) = ws.next().await.unwrap().unwrap() else {
        panic!("expected cancel acknowledgement");
    };
    assert_eq!(serde_json::from_str::<Value>(&ack).unwrap()["result"], true);
    assert_eq!(metric_samples(&node).await["qtsos_ws_subscriptions"], 0.0);
    ws.close(None).await.unwrap();
    drop(ws);
    let end = tokio::time::Instant::now() + Duration::from_secs(3);
    while metric_samples(&node).await["qtsos_ws_connections"] != 0.0 {
        assert!(tokio::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    node.shutdown().await.unwrap();
}
