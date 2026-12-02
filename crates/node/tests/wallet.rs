#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_node::wallet;
use qtsos_protocol::{safe_rlp as r, Address, U256};
use secp256k1::SecretKey;
use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn official_ethereum_v3_pbkdf2_vector_and_authentication_failures() {
    // Public vector: https://ethereum.org/developers/docs/data-structures-and-encoding/web3-secret-storage/
    let mut vector = json!({"crypto":{"cipher":"aes-128-ctr","cipherparams":{"iv":"6087dab2f9fdbbfaddc31a909735c1e6"},
        "ciphertext":"5318b4d5bcd28de64ee5559e671353e16f075ecae9f99c7a79a38af5f869aa46","kdf":"pbkdf2",
        "kdfparams":{"c":262144,"dklen":32,"prf":"hmac-sha256","salt":"ae3cd4e7013836a3df6bd7241b12db061dbe2c6785853cce422d148a624ce0bd"},
        "mac":"517ead924a9d0dc3124507e3393d175ce3ff7c1e96529c6c555ce9e51205e9b2"},"id":"3198bc9c-6672-5ab3-d995-4942343ae5b6","version":3});
    let key = wallet::decrypt(&vector, b"testpassword").unwrap();
    assert_eq!(
        hex::encode(key.secret_bytes()),
        "7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d"
    );
    assert_eq!(
        wallet::address(&key).to_string().to_lowercase(),
        "0x008aeeda4d805471df9b2a5b0f38a0c3bcba786b"
    );
    assert!(wallet::decrypt(&vector, b"wrong").is_err());
    vector["address"] = json!("0000000000000000000000000000000000000000");
    assert!(wallet::decrypt(&vector, b"testpassword").is_err());
    vector["crypto"]["kdfparams"]["c"] = json!(u64::MAX);
    assert!(wallet::decrypt(&vector, b"testpassword").is_err());
}
#[test]
fn signer_matches_independent_k256_for_all_three_transaction_types() {
    let key = SecretKey::from_slice(&[1; 32]).unwrap();
    let other = common::keys(1);
    let to = Address::with_last_byte(0x50);
    for kind in 0..=2 {
        let mut tx = json!({"type":kind,"chainId":188868,"nonce":3,"gas":100000,"to":to,"value":42,"data":"0x1234"});
        let mut fields = if kind == 0 {
            vec![r::number(3)]
        } else {
            vec![r::number(188868), r::number(3)]
        };
        if kind == 2 {
            tx["maxFeePerGas"] = json!(3_000_000_000u64);
            tx["maxPriorityFeePerGas"] = json!(1_000_000_000);
            fields.extend([r::number(1_000_000_000), r::number(3_000_000_000)]);
        } else {
            tx["gasPrice"] = json!(2_000_000_000);
            fields.push(r::number(2_000_000_000));
        }
        fields.extend([
            r::number(100000),
            r::bytes(to.as_slice()),
            r::number(42),
            r::bytes(&[0x12, 0x34]),
        ]);
        if kind != 0 {
            tx["accessList"] =
                json!([{"address":to,"storageKeys":[format!("0x{}","00".repeat(32))]}]);
            fields.push(r::list(&[r::list(&[
                r::bytes(to.as_slice()),
                r::list(&[r::bytes(&[0; 32])]),
            ])]));
        }
        let expected = executed::sign_transaction(kind, fields, &other[0], Some(188868));
        let signed = wallet::sign_transaction(&tx, &key).unwrap();
        assert_eq!(signed["raw"], format!("0x{}", hex::encode(expected)));
        tx["from"] = json!(Address::ZERO);
        assert!(wallet::sign_transaction(&tx, &key).is_err());
    }
    assert!(wallet::sign_transaction(&json!({"chainId":0}), &key).is_err());
    let _ = U256::ZERO;
}
#[test]
fn cli_creates_encrypted_keys_signs_without_broadcast_and_refuses_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("password");
    wallet::write_private(&pass, b"test-only-password\n").unwrap();
    let keystore = dir.path().join("wallet.json");
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args(args)
            .output()
            .unwrap()
    };
    let wallet_args = [
        "--keystore",
        keystore.to_str().unwrap(),
        "--password-file",
        pass.to_str().unwrap(),
    ];
    let mut args = vec!["wallet", "new"];
    args.extend(wallet_args);
    let created = call(&args);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let result: Value = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(result["privateKeyPrinted"], false);
    let stored: Value = serde_json::from_slice(&fs::read(&keystore).unwrap()).unwrap();
    assert_eq!(stored["crypto"]["kdfparams"]["c"], 600000);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&keystore).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let mut args = vec!["wallet", "address"];
    args.extend(wallet_args);
    let recovered = call(&args);
    assert!(recovered.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&recovered.stdout).unwrap()["address"],
        result["address"]
    );
    let before = fs::read(&keystore).unwrap();
    let mut args = vec!["wallet", "new"];
    args.extend(wallet_args);
    assert!(!call(&args).status.success());
    assert_eq!(fs::read(&keystore).unwrap(), before);
    let transaction = dir.path().join("transaction.json");
    fs::write(&transaction,serde_json::to_vec(&json!({"chainId":188868,"nonce":0,"gas":21000,"gasPrice":2_000_000_000u64,"to":Address::with_last_byte(0x50),"value":1})).unwrap()).unwrap();
    let out = dir.path().join("signed.json");
    let mut args = vec!["tx", "sign"];
    args.extend(wallet_args);
    args.extend([
        "--transaction",
        transaction.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ]);
    let signed = call(&args);
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    let signed: Value = serde_json::from_slice(&signed.stdout).unwrap();
    assert_eq!(signed["broadcast"], false);
    assert_eq!(signed["from"], result["address"]);
    assert!(!call(&args).status.success());
}
