#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_chain::Chain;
use qtsos_node::runtime::{RunningNode, RuntimeConfig};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn config(root: &std::path::Path) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(root.join("network"), root.join("chain"), 88868);
    config.p2p_listen = "127.0.0.1:0".parse().unwrap();
    config.http_listen = "127.0.0.1:0".parse().unwrap();
    config
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(0)
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_creation_receipts_keep_attempted_address_for_all_transaction_envelopes() {
    use qtsos_protocol::{safe_rlp as r, ChainSpec};
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let spec = ChainSpec::from_json(&common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"0x1000000000000000000"}}),
        30000,
    ))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path());
    let mut chain = Chain::open(&cfg.chain_dir, spec.clone()).unwrap();
    let mut txs = Vec::new();
    for kind in 0..=2u8 {
        let mut fields = match kind {
            0 => vec![r::number(0), r::number(2_000_000_000), r::number(100000)],
            1 => vec![
                r::number(88868),
                r::number(1),
                r::number(2_000_000_000),
                r::number(100000),
            ],
            _ => vec![
                r::number(88868),
                r::number(2),
                r::number(1_000_000_000),
                r::number(3_000_000_000),
                r::number(100000),
            ],
        };
        fields.extend([r::bytes(&[]), r::number(0), r::bytes(&[0xfe])]);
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
    let proposal = chain
        .build_proposal(sender, 0, 3, None, txs.clone())
        .unwrap();
    let header = common::sign(&proposal.header, &keys[..4]);
    let block = qtsos_chain::replace_round(
        &proposal,
        0,
        qtsos_protocol::shieldbft::ExtraData::decode(&header.extra_data)
            .unwrap()
            .seals,
    )
    .unwrap();
    chain.import(&block).unwrap();
    drop(chain);
    let node = RunningNode::start(cfg, spec).await.unwrap();
    let client = client();
    for (nonce, tx) in txs.iter().enumerate() {
        let hash = qtsos_protocol::keccak256(r::list(&[
            r::bytes(sender.as_slice()),
            r::number(nonce as u64),
        ]));
        let attempted = qtsos_protocol::Address::from_slice(&hash.as_slice()[12..]);
        let receipt = rpc(
            &client,
            &node,
            "eth_getTransactionReceipt",
            json!([qtsos_protocol::keccak256(tx)]),
        )
        .await;
        assert_eq!(receipt["result"]["status"], "0x0");
        assert_eq!(receipt["result"]["gasUsed"], "0x186a0");
        assert_eq!(receipt["result"]["contractAddress"], json!(attempted));
        assert_eq!(
            rpc(&client, &node, "eth_getCode", json!([attempted, "latest"])).await["result"],
            "0x"
        );
    }
    node.shutdown().await.unwrap();
}
async fn rpc(client: &reqwest::Client, node: &RunningNode, method: &str, params: Value) -> Value {
    client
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
async fn native_rlpx_download_executes_then_rpc_pool_gossips_to_peer() {
    let (_, spec, blocks) = executed::transfers();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let a_config = config(a.path());
    let mut chain = Chain::open(&a_config.chain_dir, spec.clone()).unwrap();
    for block in &blocks {
        chain.import(block).unwrap();
    }
    drop(chain);
    let first = RunningNode::start(a_config, spec.clone()).await.unwrap();
    let mut b_config = config(b.path());
    b_config.prune_interval_blocks = Some(1);
    b_config.peers.push(first.enode.parse().unwrap());
    let second = RunningNode::start(b_config, spec.clone()).await.unwrap();
    let client = client();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let head = rpc(&client, &second, "eth_blockNumber", json!([])).await;
        if head["result"] == "0x3" {
            break;
        }
        assert!(Instant::now() < deadline, "P2P failed to sync: {head}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        rpc(&client, &second, "net_peerCount", json!([])).await["result"],
        "0x1"
    );
    assert_eq!(
        rpc(&client, &second, "eth_syncing", json!([])).await["result"],
        false
    );
    let history = rpc(
        &client,
        &second,
        "eth_feeHistory",
        json!(["0x3", "latest", [0, 50, 100]]),
    )
    .await;
    assert_eq!(history["result"]["oldestBlock"], "0x1");
    assert_eq!(
        history["result"]["baseFeePerGas"].as_array().unwrap().len(),
        4
    );
    assert_eq!(
        history["result"]["reward"][0],
        json!(["0x430e2340", "0x430e2340", "0x430e2340"])
    );
    assert_eq!(
        rpc(
            &client,
            &second,
            "eth_feeHistory",
            json!(["0x1", "latest", [80, 20]])
        )
        .await["error"]["code"],
        -32602
    );
    assert_eq!(
        rpc(
            &client,
            &second,
            "eth_getLogs",
            json!([{"fromBlock":"0x0","toBlock":"latest"}])
        )
        .await["result"],
        json!([])
    );
    assert_eq!(
        rpc(
            &client,
            &second,
            "eth_getBlockByNumber",
            json!(["0x3", true])
        )
        .await["result"]["hash"],
        json!(blocks[2].header.hash().unwrap())
    );
    let mined = qtsos_protocol::keccak256(&blocks[0].transactions[0]);
    let receipt = rpc(
        &client,
        &second,
        "eth_getTransactionReceipt",
        json!([mined]),
    )
    .await;
    assert_eq!(receipt["result"]["gasUsed"], "0x5208");
    assert_eq!(receipt["result"]["status"], "0x1");
    let tx = executed::transfer(
        &common::keys(5)[0],
        2,
        3,
        qtsos_protocol::Address::with_last_byte(0x50),
        1000,
        21000,
    );
    let hash = qtsos_protocol::keccak256(&tx);
    assert_eq!(
        rpc(
            &client,
            &second,
            "eth_sendRawTransaction",
            json!([format!("0x{}", hex::encode(&tx))])
        )
        .await["result"],
        json!(hash)
    );
    assert_eq!(
        rpc(
            &client,
            &second,
            "eth_getTransactionCount",
            json!([common::address(&common::keys(5)[0]), "pending"])
        )
        .await["result"],
        "0x4"
    );
    loop {
        let result = rpc(&client, &first, "eth_getTransactionByHash", json!([hash])).await;
        if !result["result"].is_null() {
            assert_eq!(result["result"]["blockHash"], Value::Null);
            break;
        }
        assert!(Instant::now() < deadline, "transaction did not gossip");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let enode = second.enode.clone();
    second.shutdown().await.unwrap();
    let restarted = RunningNode::start(config(b.path()), spec).await.unwrap();
    assert_eq!(restarted.enode.split('@').next(), enode.split('@').next());
    assert_eq!(
        rpc(&client, &restarted, "eth_blockNumber", json!([])).await["result"],
        "0x3"
    );
    let recovered = rpc(
        &client,
        &restarted,
        "eth_getTransactionByHash",
        json!([hash]),
    )
    .await;
    assert_eq!(recovered["result"]["hash"], json!(hash));
    assert_eq!(recovered["result"]["blockHash"], Value::Null);
    assert_eq!(
        rpc(&client, &restarted, "txpool_status", json!([])).await["result"]["pending"],
        "0x1"
    );
    restarted.shutdown().await.unwrap();
    first.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_simulation_is_read_only_and_jsonrpc_batch_notifications_cors_work() {
    let keys = common::keys(5);
    let contract = qtsos_protocol::Address::with_last_byte(0x60);
    let genesis = common::genesis_json(
        &keys,
        json!({contract.to_string():{"nonce":"0x1","code":"0x602a600055602a60005260206000f3"}}),
        30000,
    );
    let spec = qtsos_protocol::ChainSpec::from_json(&genesis).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(dir.path()), spec).await.unwrap();
    let client = client();
    let result = rpc(
        &client,
        &node,
        "eth_call",
        json!([{"to":contract},"latest"]),
    )
    .await;
    assert_eq!(result["result"], format!("0x{}2a", "00".repeat(31)));
    assert_eq!(
        rpc(
            &client,
            &node,
            "eth_call",
            json!([{"to":contract,"gasPrice":"0x0"},"latest"])
        )
        .await["result"],
        format!("0x{}2a", "00".repeat(31))
    );
    assert_eq!(
        rpc(
            &client,
            &node,
            "eth_getStorageAt",
            json!([contract, "0x0", "latest"])
        )
        .await["result"],
        format!("0x{}", "00".repeat(32))
    );
    let estimate = rpc(&client, &node, "eth_estimateGas", json!([{"to":contract}])).await;
    assert!(estimate.get("result").is_some(), "{estimate}");
    let url = format!("http://{}/", node.http_addr);
    let batch: Value = client
        .post(&url)
        .json(&json!([
            {"jsonrpc":"2.0","id":"a","method":"eth_chainId","params":[]},
            {"jsonrpc":"2.0","method":"eth_blockNumber","params":[]},
            {"jsonrpc":"2.0","id":"b","method":"not_available","params":[]}
        ]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(batch.as_array().unwrap().len(), 2);
    assert_eq!(batch[0]["id"], "a");
    assert_eq!(batch[1]["error"]["code"], -32601);
    let notification = client
        .post(&url)
        .json(&json!({"jsonrpc":"2.0","method":"eth_blockNumber"}))
        .send()
        .await
        .unwrap();
    assert_eq!(notification.status(), 204);
    assert_eq!(
        client
            .post(&url)
            .header("origin", "https://unapproved.example")
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let malformed: Value = client
        .post(&url)
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(malformed["error"]["code"], -32700);
    let historical = rpc(&client, &node, "eth_getBalance", json!([contract, "0x1"])).await;
    assert_eq!(historical["error"]["code"], -32001);
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mined_transaction_timestamp_matches_containing_block_in_both_rpc_paths() {
    let (_, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let mut chain = Chain::open(&cfg.chain_dir, spec.clone()).unwrap();
    for block in &blocks {
        chain.import(block).unwrap();
    }
    drop(chain);
    let node = RunningNode::start(cfg, spec).await.unwrap();
    let client = client();
    let block = &blocks[0];
    let hash = qtsos_protocol::keccak256(&block.transactions[0]);
    let transaction = rpc(&client, &node, "eth_getTransactionByHash", json!([hash])).await;
    let full = rpc(&client, &node, "eth_getBlockByNumber", json!(["0x1", true])).await;
    assert_eq!(
        transaction["result"]["blockTimestamp"],
        full["result"]["timestamp"]
    );
    assert_eq!(
        full["result"]["transactions"][0]["blockTimestamp"],
        full["result"]["timestamp"]
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qbft_rpc_distinguishes_producing_and_pending_validators_and_refuses_signing() {
    use qtsos_protocol::{safe_rlp as r, shieldbft::Vote, ChainSpec};
    let initial = common::keys(1);
    let expanded = common::keys(2);
    let candidate = expanded
        .iter()
        .map(common::address)
        .find(|address| *address != common::address(&initial[0]))
        .unwrap();
    let spec = ChainSpec::from_json(&common::genesis_json(&initial, json!({}), 30000)).unwrap();
    let first = common::block(
        &spec.genesis,
        &initial,
        &initial,
        common::address(&initial[0]),
        Some(Vote {
            recipient: candidate,
            add: true,
        }),
        0,
    );
    let first = common::change_field(&first, 15, r::number(875_000_000), &initial);
    let block_hash = first.header.hash().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let mut chain = Chain::open(&cfg.chain_dir, spec.clone()).unwrap();
    chain.import(&first).unwrap();
    drop(chain);
    let client = client();
    let node = RunningNode::start(cfg, spec.clone()).await.unwrap();
    let before = rpc(&client, &node, "qtsos_status", json!([])).await;
    let original = json!([common::address(&initial[0])]);
    let next = json!(expanded.iter().map(common::address).collect::<Vec<_>>());
    for tag in ["earliest", "latest", "safe", "finalized", "0x1"] {
        assert_eq!(
            rpc(
                &client,
                &node,
                "qbft_getValidatorsByBlockNumber",
                json!([tag])
            )
            .await["result"],
            original
        );
    }
    assert_eq!(
        rpc(
            &client,
            &node,
            "qbft_getValidatorsByBlockHash",
            json!([block_hash])
        )
        .await["result"],
        original
    );
    assert_eq!(
        rpc(
            &client,
            &node,
            "qbft_getValidatorsByBlockNumber",
            json!(["pending"])
        )
        .await["result"],
        next
    );
    assert_eq!(
        rpc(
            &client,
            &node,
            "qbft_getValidatorsByBlockNumber",
            json!(["0x2"])
        )
        .await["error"]["code"],
        -32001
    );
    assert_eq!(
        rpc(
            &client,
            &node,
            "qbft_proposeValidatorVote",
            json!([candidate, "true"])
        )
        .await["error"]["code"],
        -32602
    );
    for (method, params) in [
        ("qbft_proposeValidatorVote", json!([candidate, true])),
        ("qbft_discardValidatorVote", json!([candidate])),
        ("qbft_getPendingVotes", json!([])),
    ] {
        assert_eq!(
            rpc(&client, &node, method, params).await["error"]["code"],
            -32004
        );
    }
    let after = rpc(&client, &node, "qtsos_status", json!([])).await;
    assert_eq!(before["result"]["chain"], after["result"]["chain"]);
    node.shutdown().await.unwrap();
    // Reopen then certify a two-validator block, exercising the persisted vote result.
    let cfg = config(dir.path());
    let mut chain = Chain::open(&cfg.chain_dir, spec.clone()).unwrap();
    assert_eq!(json!(chain.pending_validators()), next);
    let second = common::block(
        &first.header,
        &expanded,
        &expanded,
        common::address(&initial[0]),
        None,
        0,
    );
    let second = common::change_field(&second, 15, r::number(765_625_000), &expanded);
    chain.import(&second).unwrap();
    drop(chain);
    let node = RunningNode::start(cfg, spec).await.unwrap();
    assert_eq!(
        rpc(
            &client,
            &node,
            "qbft_getValidatorsByBlockNumber",
            json!(["latest"])
        )
        .await["result"],
        next
    );
    assert_eq!(
        rpc(
            &client,
            &node,
            "qbft_getValidatorsByBlockNumber",
            json!(["0x1"])
        )
        .await["result"],
        original
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_network_and_unsolicited_native_responses_disconnect_without_state_changes() {
    use futures::{SinkExt, StreamExt};
    use qtsos_protocol::safe_rlp as r;
    let dir = tempfile::tempdir().unwrap();
    let spec = common::spec(&common::keys(5));
    let node = RunningNode::start(config(dir.path()), spec).await.unwrap();
    let client = client();
    let peer: qtsos_node::network::PeerAddress = node.enode.parse().unwrap();
    for case in 0..3 {
        let key = secp256k1::SecretKey::new(&mut rand::thread_rng());
        let id = qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1));
        let tcp = tokio::net::TcpStream::connect(node.p2p_addr).await.unwrap();
        let mut stream = qtsos_rlpx::stream::ECIESStream::connect(tcp, key, peer.id)
            .await
            .unwrap();
        let hello = r::list(&[
            r::number(5),
            r::bytes(b"negative-test"),
            r::list(&[r::list(&[r::bytes(b"eth"), r::number(68)])]),
            r::number(0),
            r::bytes(id.as_slice()),
        ]);
        let mut packet = vec![0x80];
        packet.extend(hello);
        stream.send(packet.into()).await.unwrap();
        let _hello = stream.next().await.unwrap().unwrap();
        let status = stream.next().await.unwrap().unwrap();
        assert_eq!(status[0], 0x10);
        let body = snap::raw::Decoder::new()
            .decompress_vec(&status[1..])
            .unwrap();
        let root = r::decode(&body).unwrap();
        let mut fields = root
            .list()
            .unwrap()
            .iter()
            .map(|f| f.raw.to_vec())
            .collect::<Vec<_>>();
        if case == 0 {
            fields[1] = r::number(99);
        }
        let mut packet = vec![0x10];
        packet.extend(
            snap::raw::Encoder::new()
                .compress_vec(&r::list(&fields))
                .unwrap(),
        );
        stream.send(packet.into()).await.unwrap();
        if case != 0 {
            let _request = stream.next().await.unwrap().unwrap();
            let (code, body) = if case == 1 {
                (0x14, r::list(&[r::number(999), r::list(&[])]))
            } else {
                (4, r::list(&[]))
            };
            let mut packet = vec![code];
            packet.extend(snap::raw::Encoder::new().compress_vec(&body).unwrap());
            stream.send(packet.into()).await.unwrap();
        }
        let closed = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap();
        assert!(closed.is_none_or(|value| value.is_err()));
        assert_eq!(
            rpc(&client, &node, "eth_blockNumber", json!([])).await["result"],
            "0x0"
        );
    }
    assert_eq!(
        rpc(&client, &node, "net_peerCount", json!([])).await["result"],
        "0x0"
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_ingress_limits_slow_request_bodies_and_recovers_after_disconnect() {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(dir.path()), common::spec(&common::keys(5)))
        .await
        .unwrap();
    let mut slow = Vec::new();
    for _ in 0..8 {
        let mut tcp = tokio::net::TcpStream::connect(node.http_addr)
            .await
            .unwrap();
        tcp.write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1000000\r\n\r\n").await.unwrap();
        slow.push(tcp);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let client = client();
    let response = client
        .post(format!("http://{}/", node.http_addr))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"eth_blockNumber"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    drop(slow);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let response = client
            .post(format!("http://{}/", node.http_addr))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"eth_blockNumber"}))
            .send()
            .await
            .unwrap();
        if response.status() == 200 {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn committed_empty_bodies_need_no_download_but_still_enforce_execution_and_budget() {
    use futures::{SinkExt, StreamExt};
    use qtsos_protocol::{safe_rlp as r, Block};
    for invalid_execution in [false, true] {
        let keys = common::keys(5);
        let spec = common::spec(&keys);
        let mut parent = spec.genesis.clone();
        let mut blocks = Vec::new();
        for number in 1..=3 {
            let mut block = common::block(
                &parent,
                &keys,
                &keys[..4],
                common::address(&keys[0]),
                None,
                0,
            );
            if invalid_execution && number == 2 {
                let mut fields = block.header.fields.clone();
                fields[10] = r::number(1);
                let header = common::sign(
                    &qtsos_protocol::Header::decode(&r::list(&fields)).unwrap(),
                    &keys[..4],
                );
                block = Block::decode(&r::list(&[header.raw, r::list(&[]), r::list(&[])])).unwrap();
            }
            parent = block.header.clone();
            blocks.push(block);
        }
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.max_sync_blocks = Some(2);
        let node = RunningNode::start(cfg, spec.clone()).await.unwrap();
        let remote = node
            .enode
            .parse::<qtsos_node::network::PeerAddress>()
            .unwrap();
        let key = secp256k1::SecretKey::new(&mut rand::thread_rng());
        let id = qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1));
        let tcp = tokio::net::TcpStream::connect(node.p2p_addr).await.unwrap();
        let mut stream = qtsos_rlpx::stream::ECIESStream::connect(tcp, key, remote.id)
            .await
            .unwrap();
        let hello = r::list(&[
            r::number(5),
            r::bytes(b"empty-history-test"),
            r::list(&[r::list(&[r::bytes(b"eth"), r::number(68)])]),
            r::number(0),
            r::bytes(id.as_slice()),
        ]);
        let mut packet = vec![0x80];
        packet.extend(hello);
        stream.send(packet.into()).await.unwrap();
        stream.next().await.unwrap().unwrap();
        let own_status = stream.next().await.unwrap().unwrap();
        let body = snap::raw::Decoder::new()
            .decompress_vec(&own_status[1..])
            .unwrap();
        let root = r::decode(&body).unwrap();
        let mut fields = root
            .list()
            .unwrap()
            .iter()
            .map(|f| f.raw.to_vec())
            .collect::<Vec<_>>();
        fields[2] = r::number(4);
        fields[3] = r::bytes(parent.hash().unwrap().as_slice());
        let mut packet = vec![0x10];
        packet.extend(
            snap::raw::Encoder::new()
                .compress_vec(&r::list(&fields))
                .unwrap(),
        );
        stream.send(packet.into()).await.unwrap();
        // Reply to Tip, Anchor, and the bounded historical header request. Any body request is a failure.
        for response in [
            vec![blocks[2].header.raw.clone()],
            vec![spec.genesis.raw.clone()],
            blocks[..2].iter().map(|b| b.header.raw.clone()).collect(),
        ] {
            let packet = stream.next().await.unwrap().unwrap();
            assert_eq!(packet[0], 0x13, "empty bodies must not be downloaded");
            let body = snap::raw::Decoder::new()
                .decompress_vec(&packet[1..])
                .unwrap();
            let root = r::decode(&body).unwrap();
            let fields = root.list().unwrap();
            let mut packet = vec![0x14];
            packet.extend(
                snap::raw::Encoder::new()
                    .compress_vec(&r::list(&[fields[0].raw.to_vec(), r::list(&response)]))
                    .unwrap(),
            );
            stream.send(packet.into()).await.unwrap();
        }
        let expected = if invalid_execution { "0x1" } else { "0x2" };
        let client = client();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let value = rpc(&client, &node, "eth_blockNumber", json!([])).await;
            if value["result"] == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "empty header sync stalled: {value}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if invalid_execution {
            assert!(tokio::time::timeout(Duration::from_secs(3), stream.next())
                .await
                .unwrap()
                .is_none_or(|v| v.is_err()));
        } else {
            assert!(
                tokio::time::timeout(Duration::from_millis(100), stream.next())
                    .await
                    .is_err()
            );
        }
        node.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn older_tip_reply_never_pairs_a_new_announcement_hash_with_an_old_height() {
    use futures::{SinkExt, StreamExt};
    use qtsos_protocol::safe_rlp as r;
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let mut parent = spec.genesis.clone();
    let mut blocks = Vec::new();
    for _ in 0..3 {
        let block = common::block(
            &parent,
            &keys,
            &keys[..4],
            common::address(&keys[0]),
            None,
            0,
        );
        parent = block.header.clone();
        blocks.push(block);
    }
    let root = tempfile::tempdir().unwrap();
    let node = RunningNode::start(config(root.path()), spec).await.unwrap();
    let remote = node
        .enode
        .parse::<qtsos_node::network::PeerAddress>()
        .unwrap();
    let key = secp256k1::SecretKey::new(&mut rand::thread_rng());
    let id = qtsos_rlpx::pk2id(&key.public_key(secp256k1::SECP256K1));
    let tcp = tokio::net::TcpStream::connect(node.p2p_addr).await.unwrap();
    let mut stream = qtsos_rlpx::stream::ECIESStream::connect(tcp, key, remote.id)
        .await
        .unwrap();
    let hello = r::list(&[
        r::number(5),
        r::bytes(b"tip-race-test"),
        r::list(&[r::list(&[r::bytes(b"eth"), r::number(68)])]),
        r::number(0),
        r::bytes(id.as_slice()),
    ]);
    let mut packet = vec![0x80];
    packet.extend(hello);
    stream.send(packet.into()).await.unwrap();
    stream.next().await.unwrap().unwrap();
    let status = stream.next().await.unwrap().unwrap();
    let payload = snap::raw::Decoder::new()
        .decompress_vec(&status[1..])
        .unwrap();
    let value = r::decode(&payload).unwrap();
    let mut fields = value
        .list()
        .unwrap()
        .iter()
        .map(|f| f.raw.to_vec())
        .collect::<Vec<_>>();
    fields[2] = r::number(3);
    fields[3] = r::bytes(blocks[1].header.hash().unwrap().as_slice());
    let mut packet = vec![0x10];
    packet.extend(
        snap::raw::Encoder::new()
            .compress_vec(&r::list(&fields))
            .unwrap(),
    );
    stream.send(packet.into()).await.unwrap();
    let tip = stream.next().await.unwrap().unwrap();
    assert_eq!(tip[0], 0x13);
    let payload = snap::raw::Decoder::new().decompress_vec(&tip[1..]).unwrap();
    let tip = r::decode(&payload).unwrap();
    let request_id = tip.list().unwrap()[0].raw.to_vec();
    let new_hash = blocks[2].header.hash().unwrap();
    let announcement = r::list(&[r::list(&[r::bytes(new_hash.as_slice()), r::number(3)])]);
    let mut packet = vec![0x11];
    packet.extend(
        snap::raw::Encoder::new()
            .compress_vec(&announcement)
            .unwrap(),
    );
    stream.send(packet.into()).await.unwrap();
    let mut packet = vec![0x14];
    packet.extend(
        snap::raw::Encoder::new()
            .compress_vec(&r::list(&[
                request_id,
                r::list(&[blocks[1].header.raw.clone()]),
            ]))
            .unwrap(),
    );
    stream.send(packet.into()).await.unwrap();
    // Receiving the anchor request proves the delayed tip response has been processed.
    let anchor = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(anchor[0], 0x13);
    let status = rpc(&client(), &node, "qtsos_status", json!([])).await;
    assert_eq!(status["result"]["peers"][0]["best_number"], 3);
    assert_eq!(status["result"]["peers"][0]["best_hash"], json!(new_hash));
    node.shutdown().await.unwrap();
}
