#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_node::{
    archive::Archive,
    rpc::{BlockSource, RpcSource},
};
use qtsos_protocol::{safe_rlp as r, Block, ChainSpec, QbftVerifier};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

struct Server {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.join().unwrap();
        }
    }
}
impl Server {
    fn start(blocks: BTreeMap<u64, Vec<u8>>, chain_id: u64, bad_id: bool, large: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !flag.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // This mock uses synchronous reads with timeouts on every accepted socket.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        if let Some(request) = read_request(&stream) {
                            let id = if bad_id {
                                json!(999)
                            } else {
                                request["id"].clone()
                            };
                            let result = match request["method"].as_str().unwrap_or("") {
                                "eth_chainId" => json!(format!("0x{chain_id:x}")),
                                "eth_blockNumber" => json!(format!(
                                    "0x{:x}",
                                    blocks.keys().max().copied().unwrap_or(0)
                                )),
                                "debug_getRawBlock" => {
                                    let n = u64::from_str_radix(
                                        request["params"][0]
                                            .as_str()
                                            .unwrap()
                                            .trim_start_matches("0x"),
                                        16,
                                    )
                                    .unwrap();
                                    blocks
                                        .get(&n)
                                        .map(|b| json!(format!("0x{}", hex::encode(b))))
                                        .unwrap_or(Value::Null)
                                }
                                _ => Value::Null,
                            };
                            let body = if large {
                                "x".repeat(2048)
                            } else {
                                json!({"jsonrpc":"2.0","id":id,"result":result}).to_string()
                            };
                            let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body);
                            let _ = stream.write_all(response.as_bytes());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            stop,
            handle: Some(handle),
        }
    }
}
fn read_request(stream: &TcpStream) -> Option<Value> {
    let mut reader = BufReader::new(stream);
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line == "\r\n" {
            break;
        }
        if line.is_empty() {
            return None;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok()?;
            }
        }
    }
    if len > 65536 {
        return None;
    }
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}
fn fixture(bad_second: bool) -> (Vec<u8>, ChainSpec, BTreeMap<u64, Vec<u8>>) {
    let keys = common::keys(5);
    let genesis = common::genesis_json(&keys, json!({}), 30000);
    let spec = ChainSpec::from_json(&genesis).unwrap();
    let mut blocks = BTreeMap::new();
    blocks.insert(
        0,
        r::list(&[spec.genesis.raw.clone(), r::list(&[]), r::list(&[])]),
    );
    let one = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    let two = common::block(
        &one.header,
        &keys,
        &keys[..if bad_second { 3 } else { 4 }],
        common::address(&keys[1]),
        None,
        1,
    );
    blocks.insert(1, one.raw);
    blocks.insert(2, two.raw);
    (genesis, spec, blocks)
}
fn sync(genesis: &std::path::Path, url: &str, archive: &std::path::Path, max: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(["sync-rpc", "--genesis"])
        .arg(genesis)
        .args(["--rpc", url, "--archive"])
        .arg(archive)
        .args(["--max-blocks", max, "--timeout-secs", "2"])
        .output()
        .unwrap()
}

#[test]
fn cli_sync_resumes_and_revalidates_instead_of_trusting_tip_manifest() {
    let (genesis, _, blocks) = fixture(false);
    let server = Server::start(blocks, 88868, false, false);
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("genesis.json");
    let archive = dir.path().join("archive");
    std::fs::write(&config, genesis).unwrap();
    let first = sync(&config, &server.url, &archive, "1");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let manifest = archive.join("manifest.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(m["tip_number"], 1);
    assert_eq!(m["execution_verified"], false);
    let second = sync(&config, &server.url, &archive, "10");
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    m = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(m["tip_number"], 2);
    // Simulate crash after durable block append but before manifest replacement.
    m["tip_number"] = json!(1);
    std::fs::write(&manifest, serde_json::to_vec(&m).unwrap()).unwrap();
    let resumed = sync(&config, &server.url, &archive, "10");
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let m: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(m["tip_number"], 2);
    let block = archive.join("blocks/00000000000000000002.rlp");
    let mut bytes = std::fs::read(&block).unwrap();
    bytes.push(0);
    std::fs::write(&block, bytes).unwrap();
    assert!(!sync(&config, &server.url, &archive, "10").status.success());
}
#[test]
fn invalid_certificate_does_not_advance_archive() {
    let (genesis, _, blocks) = fixture(true);
    let server = Server::start(blocks, 88868, false, false);
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("genesis.json");
    let archive = dir.path().join("archive");
    std::fs::write(&config, genesis).unwrap();
    let result = sync(&config, &server.url, &archive, "10");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("insufficient commit seals"));
    let m: Value =
        serde_json::from_slice(&std::fs::read(archive.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(m["tip_number"], 1);
    assert!(!archive.join("blocks/00000000000000000002.rlp").exists());
}
#[test]
fn wrong_chain_or_genesis_is_rejected_before_archive_creation() {
    let (genesis, spec, mut blocks) = fixture(false);
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("genesis.json");
    std::fs::write(&config, &genesis).unwrap();
    let server = Server::start(blocks.clone(), 99, false, false);
    let archive = dir.path().join("wrong-chain");
    assert!(!sync(&config, &server.url, &archive, "1").status.success());
    assert!(!archive.exists());
    let mut altered: Value = serde_json::from_slice(&genesis).unwrap();
    altered["timestamp"] = json!("0x1");
    std::fs::write(&config, serde_json::to_vec(&altered).unwrap()).unwrap();
    let server = Server::start(blocks.clone(), 88868, false, false);
    let archive = dir.path().join("wrong-genesis");
    assert!(!sync(&config, &server.url, &archive, "1").status.success());
    assert!(!archive.exists());
    // A correct genesis header does not authenticate an altered body.
    std::fs::write(&config, &genesis).unwrap();
    blocks.insert(
        0,
        r::list(&[spec.genesis.raw, r::list(&[r::list(&[])]), r::list(&[])]),
    );
    let server = Server::start(blocks, 88868, false, false);
    let archive = dir.path().join("wrong-genesis-body");
    let result = sync(&config, &server.url, &archive, "1");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("transaction trie root mismatch"));
    assert!(!archive.exists());
}
#[test]
fn rpc_bounds_response_checks_id_and_redacts_credentials() {
    for (bad_id, large) in [(true, false), (false, true)] {
        let server = Server::start(BTreeMap::new(), 88868, bad_id, large);
        let mut rpc = RpcSource::new(&server.url, Duration::from_secs(2), 1024).unwrap();
        assert!(rpc.chain_id().is_err());
    }
    assert!(RpcSource::new("file:///tmp/data", Duration::from_secs(1), 1024).is_err());
    let mut rpc = RpcSource::new(
        "http://user:secret-password@127.0.0.1:1",
        Duration::from_millis(100),
        1024,
    )
    .unwrap();
    assert!(!rpc
        .chain_id()
        .unwrap_err()
        .to_string()
        .contains("secret-password"));
}
#[test]
fn archive_locks_source_separation_and_gap_detection() {
    let (_, spec, blocks) = fixture(false);
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("DATABASE_METADATA.json"), "{}").unwrap();
    assert!(Archive::open(
        &source.join("child"),
        &[],
        &spec.genesis,
        spec.genesis.hash().unwrap(),
        88868
    )
    .is_err());
    assert!(!source.join("child").exists());
    let own = dir.path().join("qtsos");
    std::fs::create_dir_all(own.join("chain.db")).unwrap();
    for path in [&own, &own.join("nested")] {
        assert!(Archive::open(
            path,
            &[],
            &spec.genesis,
            spec.genesis.hash().unwrap(),
            88868
        )
        .is_err());
    }
    assert!(!own.join("sync.lock").exists());
    assert!(!own.join("nested").exists());
    let root = dir.path().join("archive");
    let a = Archive::open(
        &root,
        &[],
        &spec.genesis,
        spec.genesis.hash().unwrap(),
        88868,
    )
    .unwrap();
    assert!(Archive::open(
        &root,
        &[],
        &spec.genesis,
        spec.genesis.hash().unwrap(),
        88868
    )
    .is_err());
    let two = Block::decode(&blocks[&2]).unwrap();
    a.append(&two).unwrap();
    let mut verifier = QbftVerifier::new(spec.clone()).unwrap();
    assert!(a.replay(&mut verifier, spec.genesis.clone()).is_err());
    drop(a);
    assert!(!root.join("sync.lock").exists());
}

fn owned_blocks(spec: &ChainSpec, blocks: &[Block]) -> BTreeMap<u64, Vec<u8>> {
    let mut map = BTreeMap::from([(
        0,
        r::list(&[spec.genesis.raw.clone(), r::list(&[]), r::list(&[])]),
    )]);
    map.extend(
        blocks
            .iter()
            .map(|block| (block.header.number, block.raw.clone())),
    );
    map
}
fn owned_sync(
    config: &std::path::Path,
    url: &str,
    directory: &std::path::Path,
    max: &str,
) -> Output {
    Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(["sync", "--genesis"])
        .arg(config)
        .args(["--chain-dir"])
        .arg(directory)
        .args(["--rpc", url, "--max-blocks", max, "--timeout-secs", "2"])
        .output()
        .unwrap()
}

#[test]
fn owned_cli_sync_executes_persists_resumes_and_queries_without_besu_database() {
    let (genesis, spec, blocks) = executed::transfers();
    let server = Server::start(owned_blocks(&spec, &blocks), 88868, false, false);
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("genesis.json");
    std::fs::write(&config, genesis).unwrap();
    let database = dir.path().join("qtsos");
    for max in ["1", "10"] {
        let output = owned_sync(&config, &server.url, &database, max);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("\"execution_verified\": true"));
    }
    let output = Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(["status", "--genesis"])
        .arg(&config)
        .arg("--chain-dir")
        .arg(&database)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["storage"], "QTSOS_CHAIN");
    assert_eq!(status["head"]["number"], 3);
    let output = Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(["account", "--genesis"])
        .arg(&config)
        .arg("--chain-dir")
        .arg(&database)
        .args(["--address", "0x0000000000000000000000000000000000000050"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let account: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(account["account"]["balance"], "0xbb8");
    assert!(!database.join("DATABASE_METADATA.json").exists());
    assert!(database.join("chain.db/CURRENT").is_file());
}

#[test]
fn owned_sync_stops_before_invalid_state_and_keeps_last_executed_head() {
    let (genesis, spec, mut blocks) = executed::transfers();
    blocks[1] = executed::resign_field(&blocks[1], 3, r::bytes(&[0; 32]));
    let server = Server::start(owned_blocks(&spec, &blocks), 88868, false, false);
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("genesis.json");
    std::fs::write(&config, genesis).unwrap();
    let database = dir.path().join("qtsos");
    let output = owned_sync(&config, &server.url, &database, "10");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("stateRoot"));
    let chain = qtsos_chain::Chain::open(&database, spec).unwrap();
    assert_eq!(chain.head().number, 1);
    assert!(chain.block(2).is_err());
}

#[test]
fn owned_sync_rejects_wrong_identity_before_creation_and_finalized_conflicts() {
    let (genesis, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("genesis.json");
    std::fs::write(&config, genesis).unwrap();
    let database = dir.path().join("qtsos");
    let server = Server::start(owned_blocks(&spec, &blocks), 99, false, false);
    assert!(!owned_sync(&config, &server.url, &database, "1")
        .status
        .success());
    assert!(!database.exists());
    let server = Server::start(owned_blocks(&spec, &blocks), 88868, false, false);
    assert!(owned_sync(&config, &server.url, &database, "1")
        .status
        .success());
    let mut conflict = blocks.clone();
    conflict[0] = executed::resign_field(&blocks[0], 3, r::bytes(&[0; 32]));
    let server = Server::start(owned_blocks(&spec, &conflict), 88868, false, false);
    let output = owned_sync(&config, &server.url, &database, "10");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("conflicts with the local finalized head")
    );
    assert_eq!(
        qtsos_chain::Chain::open(&database, spec)
            .unwrap()
            .head()
            .number,
        1
    );
}
