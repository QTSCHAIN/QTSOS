#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use qtsos_node::{auth::keystore, wallet};
use qtsos_protocol::{auth::HybridEnvelope, keccak256};
use secp256k1::SecretKey;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn cli(args: &[String]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn rejects(args: &[String]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_qtsos"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "unexpected success: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8(out.stderr).unwrap()
}
fn s(path: &Path) -> String {
    path.to_string_lossy().into()
}
fn key_args(root: &Path, name: &str) -> Vec<String> {
    vec![
        "--pq-keystore".into(),
        s(&root.join(name)),
        "--pq-password-file".into(),
        s(&root.join("password")),
    ]
}
fn registry_args(root: &Path, name: &str, hash: &Value) -> Vec<String> {
    vec![
        "--registry".into(),
        s(&root.join(name)),
        "--registry-hash".into(),
        hash.as_str().unwrap().into(),
    ]
}

#[test]
fn encrypted_pq_keys_authenticate_metadata_password_and_private_file_boundaries() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("pq.json");
    let meta = keystore::create(&path, b"public-test-password").unwrap();
    assert_eq!(meta["privateKeyPrinted"], false);
    assert!(keystore::create(&path, b"public-test-password").is_err());
    let key = keystore::load(&path, b"public-test-password").unwrap();
    assert!(keystore::load(&path, b"wrong-password").is_err());
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let another = root.path().join("another.json");
    keystore::create(&another, b"public-test-password").unwrap();
    assert_ne!(
        key.public_key(),
        keystore::load(&another, b"public-test-password")
            .unwrap()
            .public_key()
    );
    for (field, value) in [
        ("public_key", json!(format!("0x{}", "00".repeat(1952)))),
        ("iv", json!(format!("0x{}", "00".repeat(16)))),
        ("ciphertext", json!(format!("0x{}", "00".repeat(32)))),
        ("mac", json!(format!("0x{}", "00".repeat(48)))),
        ("iterations", json!(0)),
        ("iterations", json!(2_000_001)),
        ("cipher", json!("aes-128-ctr")),
        ("suite", json!(2)),
        ("unexpected", json!(true)),
    ] {
        let mut corrupt = original.clone();
        corrupt[field] = value;
        fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(
            keystore::load(&path, b"public-test-password").is_err(),
            "{field}"
        );
    }
    fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let link = root.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(keystore::load(&link, b"public-test-password").is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(keystore::load(&path, b"public-test-password").is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(
        keystore::load(&path, b"public-test-password")
            .unwrap()
            .public_key(),
        key.public_key()
    );
    assert!(keystore::create(&root.path().join("empty"), b"").is_err());
}

#[test]
fn offline_cli_binds_signs_rotates_and_rejects_stale_or_forged_witnesses_without_network_services()
{
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    wallet::write_private(&root.join("password"), b"public-hybrid-test-password\n").unwrap();
    let classical = SecretKey::from_slice(&[1; 32]).unwrap();
    wallet::create(
        &root.join("classic.json"),
        b"public-hybrid-test-password",
        Some(classical),
    )
    .unwrap();
    let mut genesis: Value =
        serde_json::from_slice(&common::genesis_json(&common::keys(1), json!({}), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    fs::write(
        root.join("genesis.json"),
        serde_json::to_vec(&genesis).unwrap(),
    )
    .unwrap();
    for name in ["old-pq.json", "new-pq.json"] {
        let mut args = vec!["auth".into(), "keygen".into()];
        args.extend(key_args(root, name));
        assert_eq!(cli(&args)["privateKeyPrinted"], false);
    }
    let r0 = cli(&[
        "auth".into(),
        "init-registry".into(),
        "--genesis".into(),
        s(&root.join("genesis.json")),
        "--out".into(),
        s(&root.join("r0.json")),
    ]);
    let original_registry = fs::read(root.join("r0.json")).unwrap();
    let bind = |registry: &str,
                hash: &Value,
                key: &str,
                epoch: &str,
                height: &str,
                out: &str,
                previous: bool| {
        let mut args = vec!["auth".into(), "bind".into()];
        args.extend(registry_args(root, registry, hash));
        args.extend(key_args(root, key));
        args.extend([
            "--wallet-keystore".into(),
            s(&root.join("classic.json")),
            "--wallet-password-file".into(),
            s(&root.join("password")),
            "--epoch".into(),
            epoch.into(),
            "--effective-height".into(),
            height.into(),
            "--out".into(),
            s(&root.join(out)),
        ]);
        if previous {
            args.extend([
                "--previous-keystore".into(),
                s(&root.join("old-pq.json")),
                "--previous-password-file".into(),
                s(&root.join("password")),
            ]);
        }
        args
    };
    assert_eq!(
        cli(&bind(
            "r0.json",
            &r0["registryHash"],
            "old-pq.json",
            "1",
            "0",
            "bind1.json",
            false
        ))["certificateOnly"],
        true
    );
    let apply = |reg: &str, hash: &Value, cert: &str, at: &str, out: &str| {
        let mut args = vec!["auth".into(), "apply-binding".into()];
        args.extend(registry_args(root, reg, hash));
        args.extend([
            "--binding".into(),
            s(&root.join(cert)),
            "--registered-at".into(),
            at.into(),
            "--out".into(),
            s(&root.join(out)),
        ]);
        args
    };
    let r1 = cli(&apply(
        "r0.json",
        &r0["registryHash"],
        "bind1.json",
        "0",
        "r1.json",
    ));
    assert_ne!(r1["registryHash"], r0["registryHash"]);
    let verify = |reg: &str, hash: &Value, file: &str, at: &str, phase: &str, round: &str| {
        let mut args = vec!["auth".into(), "verify".into()];
        args.extend(registry_args(root, reg, hash));
        args.extend([
            "--envelope".into(),
            s(&root.join(file)),
            "--at-height".into(),
            at.into(),
            "--purpose".into(),
            phase.into(),
            "--round".into(),
            round.into(),
        ]);
        args
    };
    let sign =
        |reg: &str, hash: &Value, key: &str, from: &str, until: &str, payload: &str, out: &str| {
            let mut args = vec!["auth".into(), "sign".into()];
            args.extend(registry_args(root, reg, hash));
            args.extend(key_args(root, key));
            args.extend([
                "--purpose".into(),
                "transaction".into(),
                "--payload".into(),
                s(&root.join(payload)),
                "--from-height".into(),
                from.into(),
                "--valid-until".into(),
                until.into(),
                "--out".into(),
                s(&root.join(out)),
            ]);
            args
        };
    for kind in 0..=2 {
        let mut tx = json!({"type":kind,"chainId":188868,"nonce":0,"gas":21000,"to":"0x0000000000000000000000000000000000000050","value":1});
        if kind == 2 {
            tx["maxFeePerGas"] = json!(3_000_000_000u64);
            tx["maxPriorityFeePerGas"] = json!(1_000_000_000u64);
        } else {
            tx["gasPrice"] = json!(2_000_000_000u64);
        }
        let signed = wallet::sign_transaction(&tx, &classical).unwrap();
        let raw = hex::decode(signed["raw"].as_str().unwrap().trim_start_matches("0x")).unwrap();
        let payload = format!("tx{kind}.bin");
        let out = format!("tx{kind}.qha");
        fs::write(root.join(&payload), &raw).unwrap();
        let report = cli(&sign(
            "r1.json",
            &r1["registryHash"],
            "old-pq.json",
            "10",
            "30",
            &payload,
            &out,
        ));
        assert_eq!(report["authorization"]["transaction_hash"], signed["hash"]);
        assert_eq!(report["chainEnforced"], false);
        let env = HybridEnvelope::decode(&fs::read(root.join(&out)).unwrap()).unwrap();
        assert_eq!(env.payload, raw);
        assert_eq!(keccak256(&env.payload).to_string(), signed["hash"]);
        let verified = cli(&verify(
            "r1.json",
            &r1["registryHash"],
            &out,
            "15",
            "transaction",
            "0",
        ));
        assert_eq!(verified["verified"], true);
        assert_eq!(verified["transactionStateValidated"], false);
    }
    for args in [
        verify(
            "r1.json",
            &r0["registryHash"],
            "tx0.qha",
            "15",
            "transaction",
            "0",
        ),
        verify(
            "r1.json",
            &r1["registryHash"],
            "tx0.qha",
            "9",
            "transaction",
            "0",
        ),
        verify(
            "r1.json",
            &r1["registryHash"],
            "tx0.qha",
            "31",
            "transaction",
            "0",
        ),
        verify(
            "r1.json",
            &r1["registryHash"],
            "tx0.qha",
            "15",
            "prepare",
            "0",
        ),
        verify(
            "r1.json",
            &r1["registryHash"],
            "tx0.qha",
            "15",
            "transaction",
            "1",
        ),
    ] {
        rejects(&args);
    }
    let mut bytes = fs::read(root.join("tx0.qha")).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(root.join("tampered.qha"), bytes).unwrap();
    rejects(&verify(
        "r1.json",
        &r1["registryHash"],
        "tampered.qha",
        "15",
        "transaction",
        "0",
    ));
    let inspection = cli(&[
        "auth".into(),
        "inspect".into(),
        "--envelope".into(),
        s(&root.join("tx0.qha")),
    ]);
    assert_eq!(inspection["pqVerified"], false);
    rejects(&bind(
        "r1.json",
        &r1["registryHash"],
        "new-pq.json",
        "2",
        "20",
        "bad-rotation.json",
        false,
    ));
    assert!(!root.join("bad-rotation.json").exists());
    cli(&bind(
        "r1.json",
        &r1["registryHash"],
        "new-pq.json",
        "2",
        "20",
        "bind2.json",
        true,
    ));
    let r2 = cli(&apply(
        "r1.json",
        &r1["registryHash"],
        "bind2.json",
        "15",
        "r2.json",
    ));
    assert_eq!(
        cli(&verify(
            "r2.json",
            &r2["registryHash"],
            "tx0.qha",
            "19",
            "transaction",
            "0"
        ))["verified"],
        true
    );
    rejects(&verify(
        "r2.json",
        &r2["registryHash"],
        "tx0.qha",
        "20",
        "transaction",
        "0",
    ));
    rejects(&verify(
        "r1.json",
        &r2["registryHash"],
        "tx0.qha",
        "19",
        "transaction",
        "0",
    ));
    rejects(&sign(
        "r2.json",
        &r2["registryHash"],
        "old-pq.json",
        "20",
        "30",
        "tx0.bin",
        "wrong-key.qha",
    ));
    cli(&sign(
        "r2.json",
        &r2["registryHash"],
        "new-pq.json",
        "20",
        "30",
        "tx0.bin",
        "new.qha",
    ));
    assert_eq!(
        cli(&verify(
            "r2.json",
            &r2["registryHash"],
            "new.qha",
            "20",
            "transaction",
            "0"
        ))["authorization"]["key_epoch"],
        2
    );
    let payload = b"public test consensus preimage";
    fs::write(root.join("consensus.bin"), payload).unwrap();
    fs::write(
        root.join("classical.hex"),
        format!(
            "0x{}",
            hex::encode(wallet::sign_digest(&classical, keccak256(payload)))
        ),
    )
    .unwrap();
    for phase in ["proposal", "prepare", "commit", "round-change"] {
        let out = format!("{phase}.qha");
        let mut args = vec!["auth".into(), "sign".into()];
        args.extend(registry_args(root, "r2.json", &r2["registryHash"]));
        args.extend(key_args(root, "new-pq.json"));
        args.extend([
            "--purpose".into(),
            phase.into(),
            "--payload".into(),
            s(&root.join("consensus.bin")),
            "--classical-signature".into(),
            s(&root.join("classical.hex")),
            "--from-height".into(),
            "100".into(),
            "--round".into(),
            "3".into(),
            "--out".into(),
            s(&root.join(&out)),
        ]);
        cli(&args);
        assert_eq!(
            cli(&verify(
                "r2.json",
                &r2["registryHash"],
                &out,
                "100",
                phase,
                "3"
            ))["verified"],
            true
        );
        rejects(&verify(
            "r2.json",
            &r2["registryHash"],
            &out,
            "101",
            phase,
            "3",
        ));
    }
    let caps = cli(&["capabilities".into()]);
    assert_eq!(caps["post_quantum"]["algorithm_implemented"], true);
    assert_eq!(caps["post_quantum"]["network_activation"], false);
    assert_eq!(caps["post_quantum_implemented"], false);
    assert_eq!(fs::read(root.join("r0.json")).unwrap(), original_registry);
}
