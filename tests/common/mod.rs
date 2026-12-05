#![allow(dead_code)]
#![allow(clippy::unwrap_used)]
use k256::ecdsa::SigningKey;
use qtsos_protocol::{
    keccak256, safe_rlp as r,
    shieldbft::{ExtraData, Vote},
    Address, Block, ChainSpec, Header,
};
use serde_json::{json, Value};

pub fn address(key: &SigningKey) -> Address {
    let p = key.verifying_key().to_encoded_point(false);
    Address::from_slice(&keccak256(&p.as_bytes()[1..]).as_slice()[12..])
}
pub fn keys(n: u8) -> Vec<SigningKey> {
    let mut keys = (1..=n)
        .map(|n| SigningKey::from_slice(&[n; 32]).unwrap())
        .collect::<Vec<_>>();
    keys.sort_by_key(address);
    keys
}
pub fn genesis_json(keys: &[SigningKey], alloc: Value, epoch: u64) -> Vec<u8> {
    let extra = ExtraData {
        consensus_seals: None,
        hybrid: None,
        vanity: vec![0; 32],
        validators: keys.iter().map(address).collect(),
        vote: None,
        round: 0,
        seals: vec![],
    };
    serde_json::to_vec(&json!({"config":{"chainId":88868,"berlinBlock":0,"londonBlock":0,"contractSizeLimit":2147483647u64,"qbft":{"blockperiodseconds":3,"epochlength":epoch,"requesttimeoutseconds":10,"miningbeneficiary":"0x0000000000000000000000000000000000001000"}},"gasLimit":"0x1c9c380","difficulty":"0x1","nonce":"0x0","timestamp":"0x0","mixHash":format!("{}",qtsos_protocol::spec::BFT_MIX),"extraData":format!("0x{}",hex::encode(extra.encode())),"alloc":alloc})).unwrap()
}
pub fn spec(keys: &[SigningKey]) -> ChainSpec {
    ChainSpec::from_json(&genesis_json(keys, json!({}), 30000)).unwrap()
}
pub fn sign(header: &Header, keys: &[SigningKey]) -> Header {
    let digest = header.commit_digest().unwrap();
    let mut extra = ExtraData::decode(&header.extra_data).unwrap();
    extra.seals = keys
        .iter()
        .map(|k| {
            let (sig, id) = k.sign_prehash_recoverable(digest.as_slice()).unwrap();
            let mut bytes = sig.to_bytes().to_vec();
            bytes.push(id.to_byte());
            bytes
        })
        .collect();
    Header::decode(&header.with_extra(&extra.encode())).unwrap()
}
pub fn block(
    parent: &Header,
    validators: &[SigningKey],
    signers: &[SigningKey],
    proposer: Address,
    vote: Option<Vote>,
    round: u64,
) -> Block {
    let extra = ExtraData {
        consensus_seals: None,
        hybrid: None,
        vanity: vec![0; 32],
        validators: validators.iter().map(address).collect(),
        vote,
        round,
        seals: vec![],
    };
    let mut f = parent.fields.clone();
    f[0] = r::bytes(parent.hash().unwrap().as_slice());
    f[2] = r::bytes(proposer.as_slice());
    f[4] = r::bytes(qtsos_protocol::block::ordered_root(&[]).as_slice());
    f[8] = r::number(parent.number + 1);
    f[10] = r::number(0);
    f[15] = r::uint(parent.next_base_fee().unwrap());
    f[11] = r::number(parent.timestamp + 3);
    f[12] = r::bytes(&extra.encode());
    let header = sign(&Header::decode(&r::list(&f)).unwrap(), signers);
    Block::decode(&r::list(&[header.raw, r::list(&[]), r::list(&[])])).unwrap()
}
pub fn change_field(block: &Block, index: usize, value: Vec<u8>, signers: &[SigningKey]) -> Block {
    let mut f = block.header.fields.clone();
    f[index] = value;
    let mut extra = ExtraData::decode(&block.header.extra_data).unwrap();
    extra.seals.clear();
    f[12] = r::bytes(&extra.encode());
    let header = sign(&Header::decode(&r::list(&f)).unwrap(), signers);
    Block::decode(&r::list(&[header.raw, r::list(&[]), r::list(&[])])).unwrap()
}
