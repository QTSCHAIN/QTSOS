#![allow(clippy::too_many_arguments)]
#![allow(dead_code)]
use crate::common::*;
use k256::ecdsa::SigningKey;
use qtsos_protocol::{
    block::{ordered_root, trie_root},
    keccak256, safe_rlp as r,
    spec::GenesisAccount,
    Address, Block, ChainSpec, Header, B256, U256,
};
use serde_json::json;
use std::collections::BTreeMap;

pub fn sign_transaction(
    kind: u8,
    mut fields: Vec<Vec<u8>>,
    key: &SigningKey,
    chain: Option<u64>,
) -> Vec<u8> {
    let mut signing_fields = fields.clone();
    if kind == 0 {
        if let Some(chain) = chain {
            signing_fields.extend([r::number(chain), r::number(0), r::number(0)]);
        }
    }
    let mut message = if kind == 0 { Vec::new() } else { vec![kind] };
    message.extend(r::list(&signing_fields));
    let (signature, id) = key
        .sign_prehash_recoverable(keccak256(message).as_slice())
        .unwrap();
    let v = if kind == 0 {
        chain.map(|id| id * 2 + 35).unwrap_or(27) + u64::from(id.to_byte())
    } else {
        u64::from(id.to_byte())
    };
    fields.extend([
        r::number(v),
        r::uint(U256::from_be_slice(&signature.to_bytes()[..32])),
        r::uint(U256::from_be_slice(&signature.to_bytes()[32..])),
    ]);
    let mut raw = if kind == 0 { Vec::new() } else { vec![kind] };
    raw.extend(r::list(&fields));
    raw
}
pub fn transfer(
    key: &SigningKey,
    kind: u8,
    nonce: u64,
    to: Address,
    value: u64,
    gas: u64,
) -> Vec<u8> {
    let price = r::number(2_000_000_000);
    let mut fields = match kind {
        0 => vec![r::number(nonce), price, r::number(gas)],
        1 => vec![r::number(88868), r::number(nonce), price, r::number(gas)],
        _ => vec![
            r::number(88868),
            r::number(nonce),
            r::number(1_000_000_000),
            r::number(3_000_000_000),
            r::number(gas),
        ],
    };
    fields.extend([r::bytes(to.as_slice()), r::number(value), r::bytes(&[])]);
    if kind != 0 {
        fields.push(r::list(&[]));
    }
    sign_transaction(kind, fields, key, Some(88868))
}
pub fn root(accounts: &BTreeMap<Address, GenesisAccount>) -> B256 {
    trie_root(
        accounts
            .iter()
            .map(|(address, account)| {
                let storage = trie_root(
                    account
                        .storage
                        .iter()
                        .filter(|(_, v)| **v != U256::ZERO)
                        .map(|(key, val)| {
                            (keccak256(key.to_be_bytes::<32>()).to_vec(), r::uint(*val))
                        })
                        .collect(),
                );
                (
                    keccak256(address).to_vec(),
                    r::list(&[
                        r::number(account.nonce),
                        r::uint(account.balance),
                        r::bytes(storage.as_slice()),
                        r::bytes(keccak256(&account.code).as_slice()),
                    ]),
                )
            })
            .collect(),
    )
}
pub fn empty_account(balance: U256) -> GenesisAccount {
    GenesisAccount {
        nonce: 0,
        balance,
        code: Vec::new(),
        storage: BTreeMap::new(),
    }
}
pub fn receipt(kind: u8, gas: u64) -> Vec<u8> {
    let mut raw = if kind == 0 { Vec::new() } else { vec![kind] };
    raw.extend(r::list(&[
        r::number(1),
        r::number(gas),
        r::bytes(&[0; 256]),
        r::list(&[]),
    ]));
    raw
}
pub fn executed_block(
    parent: &Header,
    keys: &[SigningKey],
    transactions: &[Vec<u8>],
    state: &BTreeMap<Address, GenesisAccount>,
    receipts: &[Vec<u8>],
    gas: u64,
) -> Block {
    let base = block(parent, keys, &keys[..4], address(&keys[0]), None, 0);
    let mut fields = base.header.fields;
    fields[3] = r::bytes(root(state).as_slice());
    fields[4] = r::bytes(ordered_root(transactions).as_slice());
    fields[5] = r::bytes(ordered_root(receipts).as_slice());
    fields[6] = r::bytes(&[0; 256]);
    fields[10] = r::number(gas);
    let header = sign(&Header::decode(&r::list(&fields)).unwrap(), &keys[..4]);
    let txs = transactions
        .iter()
        .map(|tx| {
            if matches!(tx.first(), Some(1 | 2)) {
                r::bytes(tx)
            } else {
                tx.clone()
            }
        })
        .collect::<Vec<_>>();
    Block::decode(&r::list(&[header.raw, r::list(&txs), r::list(&[])])).unwrap()
}
pub fn transfers() -> (Vec<u8>, ChainSpec, Vec<Block>) {
    let keys = keys(5);
    let sender = address(&keys[0]);
    let recipient = Address::with_last_byte(0x50);
    let genesis = genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"1000000000000000000"}}),
        30000,
    );
    let spec = ChainSpec::from_json(&genesis).unwrap();
    let mut state = spec.alloc.clone();
    let mut parent = spec.genesis.clone();
    let mut blocks = Vec::new();
    for (nonce, kind) in [0, 1, 2].into_iter().enumerate() {
        // Independent literal EIP-1559 fees for these three 30M-gas blocks.
        let fee = [875_000_000u64, 765_778_125, 670_189_871][nonce];
        let effective = if kind == 2 {
            fee + 1_000_000_000
        } else {
            2_000_000_000
        };
        let value = 1000;
        let tx = transfer(&keys[0], kind, nonce as u64, recipient, value, 21000);
        let sender = state.get_mut(&sender).unwrap();
        sender.nonce += 1;
        sender.balance -= U256::from(value) + U256::from(21000u64) * U256::from(effective);
        state
            .entry(recipient)
            .or_insert_with(|| empty_account(U256::ZERO))
            .balance += U256::from(value);
        state
            .entry(spec.mining_beneficiary.unwrap())
            .or_insert_with(|| empty_account(U256::ZERO))
            .balance += U256::from(21000u64) * U256::from(effective - fee);
        let block = executed_block(
            &parent,
            &keys,
            &[tx],
            &state,
            &[receipt(kind, 21000)],
            21000,
        );
        parent = block.header.clone();
        blocks.push(block);
    }
    (genesis, spec, blocks)
}

pub fn resign_field(block: &Block, index: usize, value: Vec<u8>) -> Block {
    let keys = keys(5);
    let mut fields = block.header.fields.clone();
    fields[index] = value;
    let header = sign(&Header::decode(&r::list(&fields)).unwrap(), &keys[..4]);
    let root = r::decode(&block.raw).unwrap();
    let parts = root.list().unwrap();
    Block::decode(&r::list(&[
        header.raw,
        parts[1].raw.to_vec(),
        parts[2].raw.to_vec(),
    ]))
    .unwrap()
}
