#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use serde_json::{json, Value};
use std::{path::Path, process::Command};

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn signer_initialization_separates_authority_anchor_and_admin_credentials() {
    let root = tempfile::Builder::new()
        .prefix("qts-sign-")
        .tempdir_in(if Path::new("/private/tmp").exists() {
            "/private/tmp"
        } else {
            "/tmp"
        })
        .unwrap();
    let keys = common::keys(1);
    let genesis = root.path().join("genesis.json");
    let mut value: Value =
        serde_json::from_slice(&common::genesis_json(&keys, json!({}), 30000)).unwrap();
    value["config"]["chainId"] = json!(188868);
    std::fs::write(&genesis, serde_json::to_vec(&value).unwrap()).unwrap();
    let password = root.path().join("password");
    qtsos_node::wallet::write_private(&password, b"public-test-password").unwrap();
    let keyfile = root.path().join("key.json");
    let key = secp256k1::SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    qtsos_node::wallet::create(&keyfile, b"public-test-password", Some(key)).unwrap();
    let signer = root.path().join("authority");
    let anchor = root.path().join("anchor");
    let token = root.path().join("admin.token");
    let result = cli(&[
        "signer",
        "init",
        "--genesis",
        s(&genesis),
        "--signer-dir",
        s(&signer),
        "--anchor-dir",
        s(&anchor),
        "--keystore",
        s(&keyfile),
        "--password-file",
        s(&password),
        "--admin-token-out",
        s(&token),
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let status: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(status["address"], json!(common::address(&keys[0])));
    assert_eq!(status["epoch"], 0);
    assert!(token.is_file());
    let again = cli(&[
        "signer",
        "init",
        "--genesis",
        s(&genesis),
        "--signer-dir",
        s(&signer),
        "--anchor-dir",
        s(&anchor),
        "--keystore",
        s(&keyfile),
        "--password-file",
        s(&password),
        "--admin-token-out",
        s(&root.path().join("other.token")),
    ]);
    assert!(
        !again.status.success(),
        "initialization must never reset an existing authority"
    );
}
fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

struct Authority {
    root: tempfile::TempDir,
    process: std::process::Child,
}
impl Authority {
    fn start() -> Self {
        let base = if Path::new("/private/tmp").exists() {
            "/private/tmp"
        } else {
            "/tmp"
        };
        let root = tempfile::Builder::new()
            .prefix("qts-auth-")
            .tempdir_in(base)
            .unwrap();
        let keys = common::keys(1);
        let mut genesis: Value =
            serde_json::from_slice(&common::genesis_json(&keys, json!({}), 30000)).unwrap();
        genesis["config"]["chainId"] = json!(188868);
        genesis["config"]["qbft"]["blockperiodseconds"] = json!(1);
        genesis["config"]["qbft"]["requesttimeoutseconds"] = json!(1);
        genesis["alloc"] =
            json!({common::address(&keys[0]).to_string():{"balance":"1000000000000000000000000"}});
        std::fs::write(
            root.path().join("g.json"),
            serde_json::to_vec(&genesis).unwrap(),
        )
        .unwrap();
        qtsos_node::wallet::write_private(&root.path().join("password"), b"public-test-password")
            .unwrap();
        qtsos_node::wallet::create(
            &root.path().join("key.json"),
            b"public-test-password",
            Some(secp256k1::SecretKey::from_slice(&keys[0].to_bytes()).unwrap()),
        )
        .unwrap();
        let args = vec![
            "--genesis".to_string(),
            s(&root.path().join("g.json")).to_string(),
            "--signer-dir".into(),
            s(&root.path().join("authority")).into(),
            "--anchor-dir".into(),
            s(&root.path().join("anchor")).into(),
            "--keystore".into(),
            s(&root.path().join("key.json")).into(),
            "--password-file".into(),
            s(&root.path().join("password")).into(),
        ];
        let output = Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args(["signer", "init"])
            .args(&args)
            .args(["--admin-token-out", s(&root.path().join("admin"))])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = std::fs::File::create(root.path().join("serve.log")).unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args(["signer", "serve"])
            .args(&args)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let mut authority = Self { root, process };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if authority.admin(&["status"]).status.success() {
                break;
            }
            assert!(
                authority.process.try_wait().unwrap().is_none(),
                "{}",
                std::fs::read_to_string(authority.root.path().join("serve.log")).unwrap()
            );
            assert!(std::time::Instant::now() < end, "signer startup timeout");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        authority
    }
    fn socket(&self) -> std::path::PathBuf {
        self.root.path().join("authority/control.sock")
    }
    fn admin(&self, args: &[&str]) -> std::process::Output {
        let mut all = vec!["signer"];
        all.extend_from_slice(args);
        let sock = self.socket();
        let admin = self.root.path().join("admin");
        all.extend_from_slice(&["--socket", s(&sock), "--admin-token-file", s(&admin)]);
        cli(&all)
    }
    fn grant(&self, epoch: u64, name: &str) -> std::path::PathBuf {
        let path = self.root.path().join(format!("{name}-{epoch}.json"));
        let r = self.admin(&[
            "handover",
            "--expected-epoch",
            &epoch.to_string(),
            "--instance-id",
            name,
            "--credentials-out",
            s(&path),
        ]);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        path
    }
    fn stop(&mut self) {
        let _ = self.process.kill();
        self.process.wait().unwrap();
    }
    fn spawn(&self, signer: &Path) -> std::process::Child {
        let log = std::fs::File::create(self.root.path().join("restart.log")).unwrap();
        Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args([
                "signer",
                "serve",
                "--genesis",
                s(&self.root.path().join("g.json")),
                "--signer-dir",
                s(signer),
                "--anchor-dir",
                s(&self.root.path().join("anchor")),
                "--keystore",
                s(&self.root.path().join("key.json")),
                "--password-file",
                s(&self.root.path().join("password")),
            ])
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap()
    }
    fn restart(&mut self) {
        self.process = self.spawn(&self.root.path().join("authority"));
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.admin(&["status"]).status.success() {
            assert!(
                self.process.try_wait().unwrap().is_none(),
                "{}",
                std::fs::read_to_string(self.root.path().join("restart.log")).unwrap()
            );
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }
    fn restore(&self, backup: &Path) -> std::process::Output {
        cli(&[
            "signer",
            "restore",
            "--genesis",
            s(&self.root.path().join("g.json")),
            "--signer-dir",
            s(&self.root.path().join("authority")),
            "--anchor-dir",
            s(&self.root.path().join("anchor")),
            "--backup",
            s(backup),
        ])
    }
}
impl Drop for Authority {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
fn proposal(authority: &Authority, timestamp: u64) -> Vec<u8> {
    use qtsos_protocol::safe_rlp as r;
    let spec = qtsos_protocol::ChainSpec::from_json(
        &std::fs::read(authority.root.path().join("g.json")).unwrap(),
    )
    .unwrap();
    let chain = qtsos_chain::Chain::open(authority.root.path().join("chain"), spec).unwrap();
    let block = chain
        .build_proposal(
            common::address(&common::keys(1)[0]),
            0,
            timestamp,
            None,
            vec![],
        )
        .unwrap();
    let payload = r::list(&[r::number(1), r::number(0), block.raw, r::bytes(&[])]);
    r::list(&[
        r::list(&[payload, r::bytes(&[0; 65])]),
        r::list(&[r::list(&[]), r::list(&[])]),
    ])
}
#[test]
fn signer_fences_copied_instances_and_preserves_the_signed_value_after_handover() {
    let authority = Authority::start();
    let a = authority.grant(0, "a");
    let first = qtsos_node::signer::Client::connect(&authority.socket(), &a).unwrap();
    let original = proposal(&authority, 3);
    let conflicting = proposal(&authority, 4);
    let signed = first.sign_template(0x12, &original).unwrap();
    assert!(
        first.sign_template(0x01, &original).is_err(),
        "signer must not expose a general-purpose signing oracle"
    );
    let copied = authority.root.path().join("copied.json");
    std::fs::copy(&a, &copied).unwrap();
    assert!(
        qtsos_node::signer::Client::connect(&authority.socket(), &copied).is_err(),
        "copied credentials must not attach a second process"
    );
    let b = authority.grant(1, "b");
    let second = qtsos_node::signer::Client::connect(&authority.socket(), &b).unwrap();
    assert!(
        first.sign_template(0x12, &original).is_err(),
        "old epoch must be fenced, even for retries"
    );
    assert!(
        second.sign_template(0x12, &conflicting).is_err(),
        "new instance must inherit double-sign protection"
    );
    assert_eq!(second.sign_template(0x12, &original).unwrap(), signed);
}

#[test]
fn signer_backup_restore_rejects_stale_backups_and_recovers_a_stale_primary_from_the_anchor() {
    let mut authority = Authority::start();
    let a = authority.grant(0, "a");
    let first = qtsos_node::signer::Client::connect(&authority.socket(), &a).unwrap();
    let original = proposal(&authority, 3);
    let conflicting = proposal(&authority, 4);
    let signed = first.sign_template(0x12, &original).unwrap();
    let old = authority.root.path().join("old.backup");
    assert!(authority
        .admin(&["backup", "--out", s(&old)])
        .status
        .success());
    authority.stop();
    copy_directory(
        &authority.root.path().join("authority"),
        &authority.root.path().join("old-primary"),
    );
    copy_directory(
        &authority.root.path().join("anchor"),
        &authority.root.path().join("old-anchor"),
    );
    authority.restart();
    let b = authority.grant(1, "b");
    let second = qtsos_node::signer::Client::connect(&authority.socket(), &b).unwrap();
    let current = authority.root.path().join("current.backup");
    assert!(authority
        .admin(&["backup", "--out", s(&current)])
        .status
        .success());
    let text = std::fs::read_to_string(&current).unwrap();
    assert!(!text.contains(
        std::fs::read_to_string(authority.root.path().join("admin"))
            .unwrap()
            .trim()
    ));
    assert!(!text.contains(&"01".repeat(32)));
    authority.stop();
    assert!(
        !authority.restore(&old).status.success(),
        "stale backup must never lower an epoch or signature high-water mark"
    );
    assert!(authority.restore(&current).status.success());
    let mut damaged: Value = serde_json::from_str(&text).unwrap();
    damaged["state"]["epoch"] = json!(0);
    let bad = authority.root.path().join("bad.backup");
    std::fs::write(&bad, serde_json::to_vec(&damaged).unwrap()).unwrap();
    assert!(!authority.restore(&bad).status.success());
    std::fs::rename(
        authority.root.path().join("authority"),
        authority.root.path().join("latest-primary"),
    )
    .unwrap();
    std::fs::rename(
        authority.root.path().join("old-primary"),
        authority.root.path().join("authority"),
    )
    .unwrap();
    authority.restart();
    assert!(first.sign_template(0x12, &original).is_err());
    assert!(second.sign_template(0x12, &conflicting).is_err());
    assert_eq!(second.sign_template(0x12, &original).unwrap(), signed);
    let wrong = authority.spawn(&authority.root.path().join("second-authority"));
    assert!(
        !wrong.wait_with_output().unwrap().status.success(),
        "one anchor cannot be opened by two signer processes"
    );
    authority.stop();
    std::fs::rename(
        authority.root.path().join("authority"),
        authority.root.path().join("recovered-primary"),
    )
    .unwrap();
    assert!(
        authority.restore(&current).status.success(),
        "current backup and retained anchor must rebuild a missing primary"
    );
    authority.restart();
    assert_eq!(second.sign_template(0x12, &original).unwrap(), signed);
    authority.stop();
    std::fs::rename(
        authority.root.path().join("anchor"),
        authority.root.path().join("retained-anchor"),
    )
    .unwrap();
    let process = authority.spawn(&authority.root.path().join("authority"));
    assert!(
        !process.wait_with_output().unwrap().status.success(),
        "missing anchor must not initialize a new signing history"
    );
    std::fs::rename(
        authority.root.path().join("old-anchor"),
        authority.root.path().join("anchor"),
    )
    .unwrap();
    let process = authority.spawn(&authority.root.path().join("authority"));
    assert!(
        !process.wait_with_output().unwrap().status.success(),
        "an old anchor must not override a newer primary"
    );
}
fn copy_directory(source: &Path, destination: &Path) {
    std::fs::create_dir(destination).unwrap();
    std::fs::set_permissions(
        destination,
        std::fs::metadata(source).unwrap().permissions(),
    )
    .unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_directory(&entry.path(), &destination.join(entry.file_name()));
        } else if kind.is_file() {
            std::fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

// Exercise the same versioned Unix IPC interface used by the node. The test
// knows its own process nonce; neither database internals nor private key
// operations are exposed to the caller by the signing authority.
fn ipc(authority: &Authority, credentials: &Path, session: u8, op: Value) -> Value {
    use std::io::{Read, Write};
    let credentials: Value = serde_json::from_slice(&std::fs::read(credentials).unwrap()).unwrap();
    let value = json!({"version":1,"role":"node","credentials":credentials,"session":qtsos_protocol::B256::repeat_byte(session),"request":op});
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut stream = std::os::unix::net::UnixStream::connect(authority.socket()).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
    let mut len = [0; 4];
    stream.read_exact(&mut len).unwrap();
    let mut data = vec![0; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut data).unwrap();
    serde_json::from_slice(&data).unwrap()
}
fn result(value: Value) -> Value {
    assert!(value.get("error").is_none(), "{value}");
    value["result"].clone()
}
#[test]
fn prepared_certificate_survives_signer_crash_and_handover_and_cannot_be_erased() {
    use qtsos_protocol::{safe_rlp as r, Block};
    let mut authority = Authority::start();
    let a = authority.grant(0, "prepared-a");
    let mut snapshot = result(ipc(&authority, &a, 0x41, json!({"op":"attach"})));
    let template = proposal(&authority, 3);
    let decoded = r::decode(&template).unwrap();
    let block = Block::decode(
        decoded.list().unwrap()[0].list().unwrap()[0]
            .list()
            .unwrap()[2]
            .raw,
    )
    .unwrap();
    let hash = block.header.commit_digest().unwrap();
    let signed = result(ipc(
        &authority,
        &a,
        0x41,
        json!({"op":"sign","revision":snapshot["revision"],"code":0x12,"template":hex::encode(&template)}),
    ));
    snapshot = signed["snapshot"].clone();
    let prepare = r::list(&[
        r::list(&[r::number(1), r::number(0), r::bytes(hash.as_slice())]),
        r::bytes(&[0; 65]),
    ]);
    let signed = result(ipc(
        &authority,
        &a,
        0x41,
        json!({"op":"sign","revision":snapshot["revision"],"code":0x13,"template":hex::encode(prepare)}),
    ));
    snapshot = signed["snapshot"].clone();
    let prepare = signed["message"].as_str().unwrap().to_string();
    let mut journal = snapshot["journal"].clone();
    journal["prepared"] =
        json!({"round":0,"hash":hash,"block":hex::encode(&block.raw),"prepares":[prepare]});
    result(ipc(
        &authority,
        &a,
        0x41,
        json!({"op":"progress","revision":snapshot["revision"],"journal":journal}),
    ));
    authority.stop();
    authority.restart();
    let b = authority.grant(1, "prepared-b");
    snapshot = result(ipc(&authority, &b, 0x42, json!({"op":"attach"})));
    assert_eq!(snapshot["journal"]["prepared"]["hash"], json!(hash));
    let mut erased = snapshot["journal"].clone();
    erased["prepared"] = Value::Null;
    assert!(ipc(
        &authority,
        &b,
        0x42,
        json!({"op":"progress","revision":snapshot["revision"],"journal":erased})
    )
    .get("error")
    .is_some());
    let mut progress = snapshot["journal"].clone();
    progress["round"] = json!(1);
    snapshot = result(ipc(
        &authority,
        &b,
        0x42,
        json!({"op":"progress","revision":snapshot["revision"],"journal":progress}),
    ));
    let empty_change = r::list(&[
        r::list(&[
            r::list(&[r::number(1), r::number(1), r::list(&[])]),
            r::bytes(&[0; 65]),
        ]),
        r::list(&[]),
        r::bytes(&[]),
        r::list(&[]),
    ]);
    assert!(ipc(&authority,&b,0x42,json!({"op":"sign","revision":snapshot["revision"],"code":0x15,"template":hex::encode(empty_change)})).get("error").is_some());
    let change = r::list(&[
        r::list(&[
            r::list(&[
                r::number(1),
                r::number(1),
                r::list(&[r::number(0), r::bytes(hash.as_slice())]),
            ]),
            r::bytes(&[0; 65]),
        ]),
        block.raw.clone(),
        r::bytes(&[]),
        r::list(&[hex::decode(&prepare).unwrap()]),
    ]);
    let change = result(ipc(
        &authority,
        &b,
        0x42,
        json!({"op":"sign","revision":snapshot["revision"],"code":0x15,"template":hex::encode(change)}),
    ));
    snapshot = change["snapshot"].clone();
    let rc = hex::decode(change["message"].as_str().unwrap()).unwrap();
    let cert = r::list(&[
        r::list(&[r::decode(&rc).unwrap().list().unwrap()[0].raw.to_vec()]),
        r::list(&[hex::decode(&prepare).unwrap()]),
    ]);
    let future = |block: &Block| {
        let block = qtsos_chain::replace_round(block, 1, vec![]).unwrap();
        r::list(&[
            r::list(&[
                r::list(&[r::number(1), r::number(1), block.raw, r::bytes(&[])]),
                r::bytes(&[0; 65]),
            ]),
            cert.clone(),
        ])
    };
    let wrong = proposal(&authority, 4);
    let decoded = r::decode(&wrong).unwrap();
    let wrong = Block::decode(
        decoded.list().unwrap()[0].list().unwrap()[0]
            .list()
            .unwrap()[2]
            .raw,
    )
    .unwrap();
    assert!(ipc(&authority,&b,0x42,json!({"op":"sign","revision":snapshot["revision"],"code":0x12,"template":hex::encode(future(&wrong))})).get("error").is_some(),"a future proposer must preserve the highest prepared value");
    result(ipc(
        &authority,
        &b,
        0x42,
        json!({"op":"sign","revision":snapshot["revision"],"code":0x12,"template":hex::encode(future(&block))}),
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_signer_executes_blocks_handshakes_and_fences_an_old_node_during_takeover() {
    use qtsos_node::{
        consensus::RemoteValidatorConfig,
        runtime::{RunningNode, RuntimeConfig},
    };
    let authority = Authority::start();
    let credentials = authority.grant(0, "node-a");
    let spec = qtsos_protocol::ChainSpec::from_json(
        &std::fs::read(authority.root.path().join("g.json")).unwrap(),
    )
    .unwrap();
    let config = |name: &str| {
        let mut c = RuntimeConfig::new(
            authority.root.path().join(name).join("network"),
            authority.root.path().join(name).join("chain"),
            188868,
        );
        c.p2p_listen = "127.0.0.1:0".parse().unwrap();
        c.http_listen = "127.0.0.1:0".parse().unwrap();
        c
    };
    let reader = RunningNode::start(config("reader"), spec.clone())
        .await
        .unwrap();
    let mut c = config("node-a");
    {
        let mut chain = qtsos_chain::Chain::open(&c.chain_dir, spec.clone()).unwrap();
        let key = secp256k1::SecretKey::from_slice(&[1; 32]).unwrap();
        for timestamp in 1..=20 {
            let block = chain
                .build_proposal(
                    qtsos_node::wallet::address(&key),
                    0,
                    timestamp,
                    None,
                    vec![],
                )
                .unwrap();
            let seal = qtsos_node::wallet::sign_digest(&key, block.header.commit_digest().unwrap());
            chain
                .import(&qtsos_chain::replace_round(&block, 0, vec![seal]).unwrap())
                .unwrap();
        }
    }
    c.peers.push(reader.enode.parse().unwrap());
    c.remote_validator = Some(RemoteValidatorConfig {
        socket: authority.socket(),
        credentials: credentials.clone(),
        vote_rpc: true,
    });
    let node = RunningNode::start(c, spec.clone()).await.unwrap();
    async fn rpc(node: &RunningNode, method: &str, params: Value) -> Value {
        let v: Value = reqwest::Client::new()
            .post(format!("http://{}", node.http_addr))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }
    async fn wait(node: &RunningNode, target: u64) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while u64::from_str_radix(
            rpc(node, "eth_blockNumber", json!([]))
                .await
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap()
            < target
        {
            assert!(std::time::Instant::now() < end);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    wait(&node, 22).await;
    wait(&reader, 22).await;
    let preflight_request = json!({"chainId":spec.chain_id,"networkId":188868,"genesisHash":spec.genesis.hash().unwrap(),
        "validator":common::address(&common::keys(1)[0]),"phase":"validator","rules":qtsos_node::diagnostics::RulesProfile::from(&spec),"requireIndependentSigner":true,
        "checkpoint":{"number":0,"hash":spec.genesis.hash().unwrap(),"stateRoot":spec.genesis.state_root}});
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let report = rpc(&node, "qtsos_preflight", json!([preflight_request])).await;
        if report["eligible"] == true {
            assert_eq!(report["health"]["validator"]["consensus"]["signerEpoch"], 1);
            break;
        }
        assert!(std::time::Instant::now() < end, "{report}");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let mut incoming = config("incoming");
    incoming.peers.push(node.enode.parse().unwrap());
    let incoming = RunningNode::start(incoming, spec.clone()).await.unwrap();
    wait(&incoming, 2).await;
    assert_eq!(
        rpc(&node, "qtsos_status", json!([])).await["consensus"]["signingJournal"],
        "independent_signer_anchored_wal"
    );
    assert!(!authority
        .root
        .path()
        .join("node-a/network/qbft-journal")
        .exists());
    assert!(!authority
        .root
        .path()
        .join("node-a/network/p2p-key")
        .exists());
    let mut duplicate = config("duplicate");
    duplicate.remote_validator = Some(RemoteValidatorConfig {
        socket: authority.socket(),
        credentials,
        vote_rpc: false,
    });
    assert!(RunningNode::start(duplicate, spec.clone()).await.is_err());
    let head = rpc(&node, "eth_blockNumber", json!([])).await;
    let height = u64::from_str_radix(head.as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    let next = authority.grant(1, "node-b");
    tokio::time::timeout(std::time::Duration::from_secs(5), node.stopped())
        .await
        .unwrap();
    node.shutdown().await.unwrap();
    let mut c = config("node-b");
    c.chain_dir = authority.root.path().join("node-a/chain");
    c.peers.push(reader.enode.parse().unwrap());
    c.remote_validator = Some(RemoteValidatorConfig {
        socket: authority.socket(),
        credentials: next,
        vote_rpc: true,
    });
    let replacement = RunningNode::start(c, spec).await.unwrap();
    wait(&replacement, height + 3).await;
    replacement.shutdown().await.unwrap();
    let rollback = authority.grant(2, "rollback-attempt");
    let mut rolled = config("rolled-back");
    rolled.remote_validator = Some(RemoteValidatorConfig {
        socket: authority.socket(),
        credentials: rollback,
        vote_rpc: false,
    });
    let original_spec = qtsos_protocol::ChainSpec::from_json(
        &std::fs::read(authority.root.path().join("g.json")).unwrap(),
    )
    .unwrap();
    assert!(
        RunningNode::start(rolled, original_spec).await.is_err(),
        "a fresh/rolled-back chain must not resume behind the signer high-water mark"
    );
    reader.shutdown().await.unwrap();
    incoming.shutdown().await.unwrap();
}
