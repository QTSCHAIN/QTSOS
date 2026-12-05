//! TEST ONLY: generates a separate chain and known test keys for local Besu interoperability.
#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_protocol::{keccak256, safe_rlp as r, shieldbft::ExtraData, Address, ChainSpec, U256};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("provide a NEW test output directory")?,
    );
    if directory.exists() && fs::read_dir(&directory)?.next().is_some() {
        return Err("refusing to overwrite existing directory".into());
    }
    fs::create_dir_all(&directory)?;
    let keys = common::keys(1);
    let sender = common::address(&keys[0]);
    let contract = Address::with_last_byte(0x60);
    let revert_contract = Address::with_last_byte(0x61);
    let candidate_key = k256::ecdsa::SigningKey::from_slice(&[2; 32])?;
    let candidate = common::address(&candidate_key);
    let raw = common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"1000000000000000000000000"},
        contract.to_string():{"nonce":"0x1","code":"0x602a600055602a600052600160206000a160206000f3"},
        revert_contract.to_string():{"nonce":"0x1","code":"0x63deadbeef6000526004601cfd"}}),
        30000,
    );
    let mut genesis: Value = serde_json::from_slice(&raw)?;
    genesis["config"]["chainId"] = json!(188868);
    genesis["config"]["contractSizeLimit"] = json!(24576);
    genesis["config"]["qbft"]["blockperiodseconds"] = json!(1);
    fs::write(
        directory.join("genesis.json"),
        serde_json::to_vec_pretty(&genesis)?,
    )?;
    // Public test material: preserve an existing classical commit preimage and seal for
    // detached hybrid authentication tests. No production signing keys or node activation.
    let spec = ChainSpec::from_json(&serde_json::to_vec(&genesis)?)?;
    let block = common::block(&spec.genesis, &keys, &keys, sender, None, 0);
    let mut extra = ExtraData::decode(&block.header.extra_data)?;
    fs::write(
        directory.join("consensus-seal.hex"),
        format!("0x{}", hex::encode(&extra.seals[0])),
    )?;
    extra.seals.clear();
    fs::write(
        directory.join("consensus-preimage.rlp"),
        block.header.with_extra(&extra.encode()),
    )?;
    fs::write(
        directory.join("besu-test-key"),
        hex::encode(keys[0].to_bytes()),
    )?;
    fs::write(
        directory.join("besu-candidate-key"),
        hex::encode(candidate_key.to_bytes()),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            directory.join("besu-test-key"),
            fs::Permissions::from_mode(0o600),
        )?;
        fs::set_permissions(
            directory.join("besu-candidate-key"),
            fs::Permissions::from_mode(0o600),
        )?;
    }
    for (nonce, to, value, gas) in [
        (0, Address::with_last_byte(0x50), 1000, 21000),
        (1, contract, 0, 100000),
    ] {
        let raw = executed::sign_transaction(
            0,
            vec![
                r::number(nonce),
                r::number(2_000_000_000),
                r::number(gas),
                r::bytes(to.as_slice()),
                r::number(value),
                r::bytes(&[]),
            ],
            &keys[0],
            Some(188868),
        );
        fs::write(
            directory.join(format!("tx{nonce}.hex")),
            format!("0x{}", hex::encode(raw)),
        )?;
    }
    let typed2 = executed::sign_transaction(
        2,
        vec![
            r::number(188868),
            r::number(2),
            r::number(1_000_000_000),
            r::number(3_000_000_000),
            r::number(21000),
            r::bytes(Address::with_last_byte(0x50).as_slice()),
            r::number(2000),
            r::bytes(&[]),
            r::list(&[]),
        ],
        &keys[0],
        Some(188868),
    );
    let typed1 = executed::sign_transaction(
        1,
        vec![
            r::number(188868),
            r::number(3),
            r::number(2_000_000_000),
            r::number(100000),
            r::bytes(contract.as_slice()),
            r::number(0),
            r::bytes(&[]),
            r::list(&[r::list(&[
                r::bytes(contract.as_slice()),
                r::list(&[r::bytes(&[0; 32])]),
            ])]),
        ],
        &keys[0],
        Some(188868),
    );
    fs::write(
        directory.join("tx2.hex"),
        format!("0x{}", hex::encode(typed2)),
    )?;
    fs::write(
        directory.join("tx3.hex"),
        format!("0x{}", hex::encode(typed1)),
    )?;
    // London bytecode: calldata word -> slot 0 -> LOG1 -> return word.
    let runtime = hex::decode("600035600055600054600052600160206000a160206000f3")?;
    let mut init_code = hex::decode(format!(
        "60{:02x}600c60003960{:02x}6000f3",
        runtime.len(),
        runtime.len()
    ))?;
    init_code.extend(&runtime);
    let deployed = Address::from_slice(
        &keccak256(r::list(&[r::bytes(sender.as_slice()), r::number(4)])).as_slice()[12..],
    );
    let legacy = |nonce: u64,
                  to: Option<Address>,
                  value: U256,
                  gas: u64,
                  price: u64,
                  input: &[u8],
                  chain: u64,
                  key: &k256::ecdsa::SigningKey| {
        executed::sign_transaction(
            0,
            vec![
                r::number(nonce),
                r::number(price),
                r::number(gas),
                r::bytes(
                    to.as_ref()
                        .map(|address| address.as_slice())
                        .unwrap_or_default(),
                ),
                r::uint(value),
                r::bytes(input),
            ],
            key,
            Some(chain),
        )
    };
    for (nonce, to, gas, input) in [
        (4, None, 300000, init_code.clone()),
        (
            5,
            Some(deployed),
            100000,
            U256::from(43).to_be_bytes::<32>().to_vec(),
        ),
        (6, Some(revert_contract), 100000, Vec::new()),
    ] {
        let raw = legacy(
            nonce,
            to,
            U256::ZERO,
            gas,
            2_000_000_000,
            &input,
            188868,
            &keys[0],
        );
        fs::write(
            directory.join(format!("tx{nonce}.hex")),
            format!("0x{}", hex::encode(raw)),
        )?;
    }
    let mut cases = serde_json::Map::new();
    for (name, nonce, price, value, gas, chain, key) in [
        (
            "future",
            9,
            2_000_000_000,
            U256::from(1),
            21000,
            188868,
            &keys[0],
        ),
        (
            "underpriced",
            9,
            2_100_000_000,
            U256::from(1),
            21000,
            188868,
            &keys[0],
        ),
        (
            "replacement",
            9,
            2_200_000_000,
            U256::from(1),
            21000,
            188868,
            &keys[0],
        ),
        (
            "gap7",
            7,
            2_000_000_000,
            U256::from(1),
            21000,
            188868,
            &keys[0],
        ),
        (
            "gap8",
            8,
            2_000_000_000,
            U256::from(1),
            21000,
            188868,
            &keys[0],
        ),
        (
            "wrongChain",
            7,
            2_000_000_000,
            U256::from(1),
            21000,
            88868,
            &keys[0],
        ),
        (
            "overspend",
            7,
            2_000_000_000,
            U256::from(1) << 200,
            21000,
            188868,
            &keys[0],
        ),
        (
            "unfunded",
            0,
            2_000_000_000,
            U256::from(1),
            21000,
            188868,
            &candidate_key,
        ),
        (
            "intrinsicGas",
            7,
            2_000_000_000,
            U256::from(1),
            20000,
            188868,
            &keys[0],
        ),
    ] {
        let raw = legacy(
            nonce,
            Some(Address::with_last_byte(0x50)),
            value,
            gas,
            price,
            &[],
            chain,
            key,
        );
        cases.insert(
            name.into(),
            json!({"raw":format!("0x{}", hex::encode(&raw)),"hash":keccak256(raw)}),
        );
    }
    fs::write(
        directory.join("pool-cases.json"),
        serde_json::to_vec_pretty(&cases)?,
    )?;
    fs::write(
        directory.join("public.json"),
        serde_json::to_vec_pretty(&json!({"chainId":188868,"networkId":188868,
        "sender":sender,"contract":contract,"revertContract":revert_contract,"testOnly":true,
        "validatorCandidate":candidate,"validatorPublicKey":hex::encode(&keys[0].verifying_key().to_encoded_point(false).as_bytes()[1..]),
        "candidatePublicKey":hex::encode(&candidate_key.verifying_key().to_encoded_point(false).as_bytes()[1..]),
        "deployedContract":deployed,"runtimeCode":format!("0x{}", hex::encode(runtime)),
        "initCode":format!("0x{}", hex::encode(init_code)),"initialSenderBalance":"1000000000000000000000000"}))?,
    )?;
    println!(
        "Created isolated test chain 188868 and public test keys in {}",
        directory.display()
    );
    Ok(())
}
