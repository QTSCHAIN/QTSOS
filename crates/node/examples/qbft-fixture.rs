//! PUBLIC TEST KEYS ONLY: independent five-validator chain 188868 with a sixth candidate.
#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use qtsos_node::wallet;
use qtsos_protocol::Address;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let root = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("provide a new test directory")?,
    );
    if root.exists() && fs::read_dir(&root)?.next().is_some() {
        return Err("refusing to overwrite test directory".into());
    }
    fs::create_dir_all(&root)?;
    let keys = common::keys(5);
    let candidate = k256::ecdsa::SigningKey::from_slice(&[6; 32])?;
    let alloc = keys
        .iter()
        .chain(std::iter::once(&candidate))
        .map(|key| {
            (
                common::address(key).to_string(),
                json!({"balance":"1000000000000000000000000"}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let mut genesis: Value =
        serde_json::from_slice(&common::genesis_json(&keys, Value::Object(alloc), 30000))?;
    genesis["config"]["chainId"] = json!(188868);
    genesis["alloc"][Address::with_last_byte(0x61).to_string()] =
        json!({"nonce":"0x1","code":"0x63deadbeef6000526004601cfd"});
    genesis["config"]["contractSizeLimit"] = json!(24576);
    genesis["config"]["qbft"]["blockperiodseconds"] = json!(1);
    genesis["config"]["qbft"]["requesttimeoutseconds"] = json!(2);
    fs::write(
        root.join("genesis.json"),
        serde_json::to_vec_pretty(&genesis)?,
    )?;
    wallet::write_private(&root.join("password"), b"public-isolated-test-password\n")?;
    let mut validators = Vec::new();
    for (index, key) in keys.iter().chain(std::iter::once(&candidate)).enumerate() {
        let private = root.join(format!("validator-{index}.key"));
        let keystore = root.join(format!("validator-{index}.json"));
        wallet::write_private(&private, hex::encode(key.to_bytes()).as_bytes())?;
        wallet::create(
            &keystore,
            b"public-isolated-test-password",
            Some(secp256k1::SecretKey::from_slice(&key.to_bytes())?),
        )?;
        validators.push(json!({"index":index,"address":common::address(key),"publicKey":hex::encode(&key.verifying_key().to_encoded_point(false).as_bytes()[1..]),"keystore":keystore,"privateKeyFile":private,"initialValidator":index<5}));
    }
    fs::write(
        root.join("transfer.json"),
        serde_json::to_vec_pretty(
            &json!({"chainId":188868,"nonce":0,"type":2,"gas":21000,"maxFeePerGas":3_000_000_000u64,"maxPriorityFeePerGas":1_000_000_000,"to":Address::with_last_byte(0x50),"value":12345}),
        )?,
    )?;
    fs::write(
        root.join("public.json"),
        serde_json::to_vec_pretty(
            &json!({"chainId":188868,"networkId":188868,"testOnly":true,"validators":validators,"passwordFile":root.join("password")}),
        )?,
    )?;
    println!("Created isolated ShieldBFT chain 188868 with five public test validators and one candidate in {}",root.display());
    Ok(())
}
