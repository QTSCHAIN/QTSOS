#![allow(dead_code, clippy::unwrap_used)]
use crate::{common, executed};
use qtsos_chain::Chain;
use qtsos_protocol::{safe_rlp as r, shieldbft::ExtraData, Address, ChainSpec, U256};
use serde_json::json;

pub fn contract() -> Address {
    Address::with_last_byte(0x70)
}
pub fn code() -> Vec<u8> {
    // Nonempty input writes slot 0; empty input returns storage, NUMBER, TIMESTAMP,
    // BASEFEE and BLOCKHASH(1), each as a 32-byte word.
    hex::decode(
        "3615600c57600035600055005b60005460005243602052426040524860605260014060805260a06000f3",
    )
    .unwrap()
}
pub fn spec() -> ChainSpec {
    let keys = common::keys(5);
    ChainSpec::from_json(&common::genesis_json(&keys, json!({
        common::address(&keys[0]).to_string(): {"balance":"1000000000000000000"},
        contract().to_string(): {"code":format!("0x{}",hex::encode(code())),"storage":{"0x0":"0x7"}},
    }), 3)).unwrap()
}
pub fn append(chain: &mut Chain, nonce: u64, value: u64) {
    let keys = common::keys(5);
    let tx = executed::sign_transaction(
        0,
        vec![
            r::number(nonce),
            r::number(2_000_000_000),
            r::number(100000),
            r::bytes(contract().as_slice()),
            r::number(value),
            r::bytes(&U256::from(value).to_be_bytes::<32>()),
        ],
        &keys[0],
        Some(chain.chain_id()),
    );
    let block = chain
        .build_proposal(
            common::address(&keys[0]),
            0,
            chain.head().timestamp + 3,
            None,
            vec![tx],
        )
        .unwrap();
    let header = common::sign(&block.header, &keys[..4]);
    let sealed = qtsos_chain::replace_round(
        &block,
        0,
        ExtraData::decode(&header.extra_data).unwrap().seals,
    )
    .unwrap();
    chain.import(&sealed).unwrap();
}
