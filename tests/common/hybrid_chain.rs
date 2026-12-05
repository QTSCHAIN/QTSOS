#![allow(dead_code, clippy::unwrap_used)]
use crate::{common, executed};
use qtsos_protocol::{auth::*, safe_rlp as r, shieldbft::ExtraData, Address, ChainSpec, U256};
use serde_json::{json, Value};
pub fn classical(n: u8) -> k256::ecdsa::SigningKey {
    k256::ecdsa::SigningKey::from_slice(&[n; 32]).unwrap()
}
pub fn address(n: u8) -> Address {
    common::address(&classical(n))
}
pub fn pq(n: u8) -> Mldsa65Secret {
    Mldsa65Secret::from_seed(&[n; 32])
}
pub fn genesis(activation: u64) -> Vec<u8> {
    let mut v:Value=serde_json::from_slice(&common::genesis_json(&common::keys(1),json!({address(1).to_string():{"balance":"1000000000000000000000000"},address(2).to_string():{"balance":"1000000000000000000000000"}}),3)).unwrap();
    v["config"]["chainId"] = json!(188869);
    v["config"]["qbft"]["blockperiodseconds"] = json!(1);
    v["config"]["qbft"]["requesttimeoutseconds"] = json!(2);
    let config = HybridConfig {
        version: 1,
        suite: 1,
        activation_height: activation,
        genesis_keys: vec![GenesisKey {
            signer: address(1),
            public_key: pq(11).public_key(),
        }],
    };
    let mut extra = ExtraData::decode(
        &hex::decode(v["extraData"].as_str().unwrap().trim_start_matches("0x")).unwrap(),
    )
    .unwrap();
    extra.hybrid = Some(config.genesis_extension().unwrap());
    v["extraData"] = json!(format!("0x{}", hex::encode(extra.encode())));
    v["config"]["qtsHybrid"] = serde_json::to_value(config).unwrap();
    serde_json::to_vec(&v).unwrap()
}
pub fn spec(activation: u64) -> ChainSpec {
    ChainSpec::from_json(&genesis(activation)).unwrap()
}
pub fn raw(owner: u8, nonce: u64, to: Address, input: Vec<u8>, price: u64) -> Vec<u8> {
    executed::sign_transaction(
        0,
        vec![
            r::number(nonce),
            r::number(price),
            r::number(if input.is_empty() { 21000 } else { 800000 }),
            r::bytes(to.as_slice()),
            r::number(0),
            r::bytes(&input),
        ],
        &classical(owner),
        Some(188869),
    )
}
pub fn envelope(
    spec: &ChainSpec,
    owner: u8,
    epoch: u64,
    from: u64,
    until: u64,
    raw: Vec<u8>,
    key: &Mldsa65Secret,
) -> HybridEnvelope {
    HybridEnvelope::sign(
        AuthenticationContext {
            genesis_hash: spec.genesis.hash().unwrap(),
            chain_id: spec.chain_id,
            protocol_version: 1,
            height: from,
            round: 0,
            purpose: Purpose::Transaction.id(),
            signer: address(owner),
            key_epoch: epoch,
        },
        until,
        raw,
        vec![],
        key,
    )
    .unwrap()
}
pub fn binding(
    spec: &ChainSpec,
    owner: u8,
    epoch: u64,
    effective: u64,
    key: &Mldsa65Secret,
    old: Option<&Mldsa65Secret>,
) -> KeyBinding {
    let b = KeyBinding::request(
        ChainIdentity {
            chain_id: spec.chain_id,
            genesis_hash: spec.genesis.hash().unwrap(),
        },
        address(owner),
        epoch,
        effective,
        key.public_key(),
    );
    let (sig, id) = classical(owner)
        .sign_prehash_recoverable(b.signing_hash().unwrap().as_slice())
        .unwrap();
    let mut signature = sig.to_bytes().to_vec();
    signature.push(id.to_byte());
    b.authorize(signature, key, old).unwrap()
}
pub fn recipient() -> Address {
    Address::with_last_byte(0x50)
}
pub fn funded() -> U256 {
    U256::from(10u64).pow(U256::from(24))
}
