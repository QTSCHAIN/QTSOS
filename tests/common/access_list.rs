#![allow(dead_code, clippy::unwrap_used)]
use crate::common;
use qtsos_chain::{CallRequest, Chain};
use qtsos_protocol::{shieldbft::ExtraData, Address, ChainSpec, U256};
use serde_json::json;

pub fn addr(byte: u8) -> Address {
    Address::with_last_byte(byte)
}
pub fn sender() -> Address {
    common::address(&common::keys(5)[0])
}
fn invoke(op: u8, target: Address) -> String {
    format!(
        "{}73{}61ffff{op:02x}5000",
        "6000".repeat(if matches!(op, 0xf1 | 0xf2) { 5 } else { 4 }),
        hex::encode(target)
    )
}
pub fn spec(extra: Option<(Address, Vec<u8>)>) -> ChainSpec {
    let mut alloc = json!({
        sender().to_string():{"balance":"1000000000000000000"},
        addr(0x90).to_string():{"balance":"99"},
        addr(0x70).to_string():{"code":"0x6000545000","storage":{"0x0":"0x7"}},
        addr(0x71).to_string():{"code":"0x602a60005500","storage":{"0x0":"0x7"}},
        addr(0x72).to_string():{"code":format!("0x73{}315000",hex::encode(addr(0x90)))},
        addr(0x74).to_string():{"code":"0x6000545060006000fd"},
        addr(0x75).to_string():{"code":format!("0x{}",invoke(0xf4,addr(0x74)))},
        addr(0x76).to_string():{"code":format!("0x73{}315073{}315073{}3b5000",hex::encode(addr(1)),hex::encode(sender()),hex::encode(addr(0x76)))},
        addr(0x77).to_string():{"code":format!("0x73{}ff",hex::encode(addr(0x90))),"balance":"10"},
        addr(0x78).to_string():{"code":"0x3615600c57600035600055005b600054315000","storage":{"0x0":"0x90"}},
        addr(0x79).to_string():{"code":"0x5a315000"},
        addr(0x7a).to_string():{"code":format!("0x{}",invoke(0xf1,addr(0x70)))},
        addr(0x7b).to_string():{"code":format!("0x{}",invoke(0xf2,addr(0x70)))},
        addr(0x7c).to_string():{"code":format!("0x{}",invoke(0xf4,addr(0x70)))},
        addr(0x7d).to_string():{"code":format!("0x{}",invoke(0xfa,addr(0x70)))},
        addr(0x7e).to_string():{"code":"0x41315000"}
    });
    if let Some((address, code)) = extra {
        alloc[address.to_string()] = json!({"code":format!("0x{}",hex::encode(code))});
    }
    ChainSpec::from_json(&common::genesis_json(&common::keys(5), alloc, 3)).unwrap()
}
pub fn request(to: Option<Address>) -> CallRequest {
    CallRequest {
        from: sender(),
        to,
        value: U256::ZERO,
        input: vec![],
        gas: 100000,
        gas_price: None,
        priority_fee: None,
        access_list: vec![],
    }
}
// The signed historical transition is assembled in each caller using its transaction helper.
pub fn import_signed(chain: &mut Chain, raw: Vec<u8>) {
    let keys = common::keys(5);
    let block = chain
        .build_proposal(sender(), 0, chain.head().timestamp + 3, None, vec![raw])
        .unwrap();
    let header = common::sign(&block.header, &keys[..4]);
    chain
        .import(
            &qtsos_chain::replace_round(
                &block,
                0,
                ExtraData::decode(&header.extra_data).unwrap().seals,
            )
            .unwrap(),
        )
        .unwrap();
}
