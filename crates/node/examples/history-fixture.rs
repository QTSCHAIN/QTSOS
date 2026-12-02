//! Public, deterministic offline fixtures. Never use these keys on a real network.
#![allow(clippy::unwrap_used)]
#![allow(clippy::too_many_arguments)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use k256::ecdsa::SigningKey;
use qtsos_chain::Chain;
use qtsos_protocol::{
    keccak256, safe_rlp as r, shieldbft::Vote, Address, Block, ChainSpec, Header,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
};

const ID: u64 = 188868;
const GAS: u64 = 700_000_000;
fn transaction(
    key: &SigningKey,
    kind: u8,
    nonce: u64,
    to: Option<Address>,
    input: &[u8],
    gas: u64,
) -> Vec<u8> {
    let mut fields = match kind {
        0 => vec![r::number(nonce), r::number(2_000_000_000), r::number(gas)],
        1 => vec![
            r::number(ID),
            r::number(nonce),
            r::number(2_000_000_000),
            r::number(gas),
        ],
        _ => vec![
            r::number(ID),
            r::number(nonce),
            r::number(1_000_000_000),
            r::number(3_000_000_000),
            r::number(gas),
        ],
    };
    fields.extend([
        r::bytes(to.as_ref().map(|a| a.as_slice()).unwrap_or(&[])),
        r::number(0),
        r::bytes(input),
    ]);
    if kind != 0 {
        fields.push(r::list(&[]));
    }
    executed::sign_transaction(kind, fields, key, Some(ID))
}
fn creation(sender: Address, nonce: u64) -> Address {
    let hash = keccak256(r::list(&[r::bytes(sender.as_slice()), r::number(nonce)]));
    Address::from_slice(&hash.as_slice()[12..])
}
fn init(runtime: &[u8]) -> Vec<u8> {
    let size = (runtime.len() as u32).to_be_bytes();
    let mut code = vec![
        0x62, size[1], size[2], size[3], 0x60, 16, 0x60, 0, 0x39, 0x62, size[1], size[2], size[3],
        0x60, 0, 0xf3,
    ];
    code.extend(runtime);
    code
}
fn assemble(header: Header, transactions: &[Vec<u8>]) -> Block {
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
fn mutate(block: &Block, index: usize, value: Vec<u8>, keys: &[SigningKey]) -> Block {
    let mut fields = block.header.fields.clone();
    fields[index] = value;
    assemble(
        common::sign(&Header::decode(&r::list(&fields)).unwrap(), keys),
        &block.transactions,
    )
}
struct Fixture {
    root: std::path::PathBuf,
    chain: Chain,
    keys: Vec<SigningKey>,
    writer: BufWriter<fs::File>,
    transactions: Vec<Value>,
    cases: Vec<Value>,
    accounts: Vec<Address>,
    nonce: u64,
}
impl Fixture {
    fn new(root: &Path, limit: u64) -> Self {
        fs::create_dir(root).unwrap();
        let keys = common::keys(5);
        let sender = common::address(&keys[0]);
        let mut genesis: Value = serde_json::from_slice(&common::genesis_json(
            &keys,
            json!({sender.to_string():{"balance":"0x1000000000000000000000000000000"}}),
            30000,
        ))
        .unwrap();
        genesis["config"]["chainId"] = json!(ID);
        genesis["config"]["contractSizeLimit"] = json!(limit);
        genesis["config"]["zeroBaseFee"] = json!(false);
        // Preserve the original nesting. Besu uses its London default (1 Gwei) at block zero.
        genesis["config"]["baseFeePerGas"] = json!("0x5F5E100");
        genesis["gasLimit"] = json!("0x29b92700");
        let raw = serde_json::to_vec_pretty(&genesis).unwrap();
        fs::write(root.join("genesis.json"), &raw).unwrap();
        let chain =
            Chain::open(root.join("producer"), ChainSpec::from_json(&raw).unwrap()).unwrap();
        let mut writer = BufWriter::new(fs::File::create(root.join("history.rlp")).unwrap());
        writer.write_all(&chain.block(0).unwrap().raw).unwrap();
        Self {
            root: root.to_path_buf(),
            chain,
            keys,
            writer,
            transactions: vec![],
            cases: vec![],
            accounts: vec![
                sender,
                Address::from([0x99; 20]),
                Address::from_slice(
                    &hex::decode("0000000000000000000000000000000000001000").unwrap(),
                ),
            ],
            nonce: 0,
        }
    }
    fn push(
        &mut self,
        name: &str,
        kind: u8,
        to: Option<Address>,
        input: &[u8],
        gas: u64,
        status: bool,
        code_size: Option<usize>,
    ) -> Block {
        let tx = transaction(&self.keys[0], kind, self.nonce, to, input, gas);
        let address = if to.is_none() {
            Some(creation(self.accounts[0], self.nonce))
        } else {
            None
        };
        self.nonce += 1;
        let block = self.block(Some(tx.clone()), 0, None);
        let mut record = json!({"name":name,"hash":keccak256(&tx),"status":if status {"0x1"} else {"0x0"},"transactionBytes":tx.len(),"blockNumber":block.header.number,"gasUsed":block.header.gas_used,"blockBytes":block.raw.len()});
        if let Some(address) = address {
            self.accounts.push(address);
            record["address"] = json!(address);
            record["codeBytes"] = json!(code_size.unwrap());
        }
        self.transactions.push(record.clone());
        self.cases.push(record);
        block
    }
    fn block(&mut self, tx: Option<Vec<u8>>, author: usize, vote: Option<Vote>) -> Block {
        let proposal = self
            .chain
            .build_proposal(
                common::address(&self.keys[author]),
                0,
                self.chain.head().timestamp + 3,
                vote,
                tx.into_iter().collect(),
            )
            .unwrap();
        let validators = self.chain.pending_validators();
        let all = common::keys(6);
        let signers = all
            .into_iter()
            .filter(|k| validators.contains(&common::address(k)))
            .collect::<Vec<_>>();
        let signed = common::sign(&proposal.header, &signers);
        let block = assemble(signed, &proposal.transactions);
        self.chain.import(&block).unwrap();
        self.writer.write_all(&block.raw).unwrap();
        block
    }
    fn finish(mut self, checkpoints: Vec<u64>) {
        self.writer.flush().unwrap();
        let value = json!({"headNumber":self.chain.head().number,"headHash":self.chain.head().hash().unwrap(),"transactions":self.transactions,"cases":self.cases,"accounts":self.accounts,"validatorCheckpoints":checkpoints});
        fs::write(
            self.root.join("expected.json"),
            serde_json::to_vec_pretty(&value).unwrap(),
        )
        .unwrap();
        drop(self.chain);
        // The producer is disposable; only the block stream is used by either replay client.
        fs::remove_dir_all(self.root.join("producer")).unwrap();
    }
}
fn main() {
    let root = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    for entry in fs::read_dir(&root).unwrap() {
        assert_eq!(
            entry.unwrap().file_name(),
            "generator.log",
            "fixture root must be empty (apart from its redirected generator.log)"
        );
    }
    fs::write(root.join("reader.key"), hex::encode([0x77; 32])).unwrap();
    let mut f = Fixture::new(&root.join("original-rules"), 2_147_483_647);
    let recipient = f.accounts[1];
    let first = f.push(
        "legacy-intrinsic-exact",
        0,
        Some(recipient),
        &[],
        21000,
        true,
        None,
    );
    let genesis = f.chain.block(0).unwrap();
    let mut invalid = Vec::new();
    for (name, block) in [
        (
            "state-root",
            mutate(
                &first,
                3,
                r::bytes(genesis.header.state_root.as_slice()),
                &f.keys,
            ),
        ),
        (
            "receipts-root",
            mutate(
                &first,
                5,
                r::bytes(genesis.header.receipts_root.as_slice()),
                &f.keys,
            ),
        ),
        ("gas-used", mutate(&first, 10, r::number(20999), &f.keys)),
        ("base-fee", mutate(&first, 15, r::number(1), &f.keys)),
        (
            "gas-limit-delta",
            mutate(&first, 9, r::number(GAS + GAS / 1024), &f.keys),
        ),
        ("block-period", mutate(&first, 11, r::number(2), &f.keys)),
        (
            "logs-bloom",
            mutate(&first, 6, r::bytes(&[1; 256]), &f.keys),
        ),
    ] {
        let filename = format!("invalid-{name}.rlp");
        fs::write(
            f.root.join(&filename),
            [genesis.raw.clone(), block.raw.clone()].concat(),
        )
        .unwrap();
        invalid.push(json!({"name":name,"file":filename,"headNumber":1,"headHash":block.header.hash().unwrap()}));
    }
    // Re-sign an otherwise well-formed block after replacing its transaction. Invalid execution
    // must fail even when tx root and commit certificate are correct.
    for (name, tx) in [
        (
            "intrinsic-minus-one",
            transaction(&f.keys[0], 0, 0, Some(recipient), &[], 20999),
        ),
        (
            "block-gas-overflow",
            transaction(&f.keys[0], 0, 0, Some(recipient), &[], GAS + 1),
        ),
        (
            "wrong-nonce",
            transaction(&f.keys[0], 0, 1, Some(recipient), &[], 21000),
        ),
        (
            "wrong-chain-id",
            executed::transfer(&f.keys[0], 0, 0, recipient, 0, 21000),
        ),
    ] {
        let mut fields = first.header.fields.clone();
        fields[4] =
            r::bytes(qtsos_protocol::block::ordered_root(std::slice::from_ref(&tx)).as_slice());
        let bad = assemble(
            common::sign(&Header::decode(&r::list(&fields)).unwrap(), &f.keys),
            &[tx],
        );
        let filename = format!("invalid-{name}.rlp");
        fs::write(
            f.root.join(&filename),
            [genesis.raw.clone(), bad.raw.clone()].concat(),
        )
        .unwrap();
        invalid.push(json!({"name":name,"file":filename,"headNumber":1,"headHash":bad.header.hash().unwrap()}));
    }
    let txs = vec![
        transaction(&f.keys[0], 0, 0, Some(recipient), &[], 21000),
        transaction(&f.keys[0], 0, 1, Some(recipient), &[], GAS),
    ];
    let mut fields = first.header.fields.clone();
    fields[4] = r::bytes(qtsos_protocol::block::ordered_root(&txs).as_slice());
    let bad = assemble(
        common::sign(&Header::decode(&r::list(&fields)).unwrap(), &f.keys),
        &txs,
    );
    fs::write(
        f.root.join("invalid-remaining-gas.rlp"),
        [genesis.raw.clone(), bad.raw.clone()].concat(),
    )
    .unwrap();
    invalid.push(json!({"name":"remaining-gas","file":"invalid-remaining-gas.rlp","headNumber":1,"headHash":bad.header.hash().unwrap()}));
    fs::write(
        f.root.join("invalid.json"),
        serde_json::to_vec_pretty(&invalid).unwrap(),
    )
    .unwrap();
    f.push(
        "access-list-envelope",
        1,
        Some(recipient),
        &[],
        21000,
        true,
        None,
    );
    f.push(
        "dynamic-fee-envelope",
        2,
        Some(recipient),
        &[],
        21000,
        true,
        None,
    );
    let input = vec![1; 24 * 1024 * 1024];
    f.push(
        "24MiB-calldata-above-target-gas",
        2,
        Some(recipient),
        &input,
        21000 + input.len() as u64 * 16,
        true,
        None,
    );
    drop(input);
    let invalid_contract = creation(f.accounts[0], f.nonce);
    f.push(
        "invalid-opcode-deploy",
        0,
        None,
        &init(&[0xfe]),
        100000,
        true,
        Some(1),
    );
    f.push(
        "exact-700m-block-gas",
        0,
        Some(invalid_contract),
        &[],
        GAS,
        false,
        None,
    );
    for size in [24575, 24576, 24577, 65536, 1024 * 1024, 3 * 1024 * 1024] {
        f.push(
            &format!("runtime-{size}"),
            0,
            None,
            &init(&vec![0; size]),
            GAS,
            true,
            Some(size),
        );
    }
    f.push(
        "code-deposit-gas-exhausted",
        0,
        None,
        &init(&vec![0; 3_500_000]),
        GAS,
        false,
        Some(0),
    );
    let storage = creation(f.accounts[0], f.nonce);
    f.push(
        "storage-log-contract",
        0,
        None,
        &init(&hex::decode("60003560005560006000a000").unwrap()),
        100000,
        true,
        Some(12),
    );
    let mut input = vec![0; 32];
    input[31] = 1;
    f.push(
        "storage-set-and-log",
        1,
        Some(storage),
        &input,
        100000,
        true,
        None,
    );
    f.push(
        "storage-clear-refund",
        2,
        Some(storage),
        &[0; 32],
        100000,
        true,
        None,
    );
    let revert = creation(f.accounts[0], f.nonce);
    f.push(
        "revert-contract",
        0,
        None,
        &init(&hex::decode("60006000fd").unwrap()),
        100000,
        true,
        Some(5),
    );
    f.push(
        "revert-retains-gas-accounting",
        2,
        Some(revert),
        &[],
        100000,
        false,
        None,
    );
    // The largest permitted gas-limit change is delta-1. The next block restores 700m.
    let proposal = f
        .chain
        .build_proposal(
            common::address(&f.keys[0]),
            0,
            f.chain.head().timestamp + 3,
            None,
            vec![],
        )
        .unwrap();
    let adjusted = mutate(&proposal, 9, r::number(GAS + GAS / 1024 - 1), &f.keys);
    f.chain.import(&adjusted).unwrap();
    f.writer.write_all(&adjusted.raw).unwrap();
    f.cases.push(json!({"name":"gas-limit-delta-minus-one","number":adjusted.header.number,"gasLimit":adjusted.header.gas_limit}));
    let proposal = f
        .chain
        .build_proposal(
            common::address(&f.keys[0]),
            0,
            f.chain.head().timestamp + 3,
            None,
            vec![],
        )
        .unwrap();
    let restored = mutate(&proposal, 9, r::number(GAS), &f.keys);
    f.chain.import(&restored).unwrap();
    f.writer.write_all(&restored.raw).unwrap();
    let candidate = common::keys(6)
        .into_iter()
        .map(|k| common::address(&k))
        .find(|a| !f.chain.pending_validators().contains(a))
        .unwrap();
    while f.chain.head().number < 30009 {
        let height = f.chain.head().number + 1;
        let (author, vote) = match height {
            29998 => (
                0,
                Some(Vote {
                    recipient: candidate,
                    add: true,
                }),
            ),
            29999 => (
                1,
                Some(Vote {
                    recipient: candidate,
                    add: true,
                }),
            ),
            30000 => (
                2,
                Some(Vote {
                    recipient: candidate,
                    add: true,
                }),
            ),
            30001 => (
                2,
                Some(Vote {
                    recipient: candidate,
                    add: true,
                }),
            ),
            30002 => (
                0,
                Some(Vote {
                    recipient: candidate,
                    add: true,
                }),
            ),
            30003 => (
                1,
                Some(Vote {
                    recipient: candidate,
                    add: true,
                }),
            ),
            30005 => (
                0,
                Some(Vote {
                    recipient: candidate,
                    add: false,
                }),
            ),
            30006 => (
                1,
                Some(Vote {
                    recipient: candidate,
                    add: false,
                }),
            ),
            30007 => (
                2,
                Some(Vote {
                    recipient: candidate,
                    add: false,
                }),
            ),
            30008 => (
                3,
                Some(Vote {
                    recipient: candidate,
                    add: false,
                }),
            ),
            _ => (0, None),
        };
        f.block(None, author, vote);
        if height >= 29998 {
            let count = f.chain.pending_validators().len();
            let expected = if (30003..=30007).contains(&height) {
                6
            } else {
                5
            };
            assert_eq!(count, expected, "epoch vote reset or majority at #{height}");
            f.cases.push(json!({"name":"epoch-validator-transition","number":height,"validatorsForNextBlock":count}));
        }
    }
    f.finish(vec![
        0, 29998, 29999, 30000, 30001, 30002, 30003, 30004, 30007, 30008, 30009,
    ]);
    let mut f = Fixture::new(&root.join("contract-limit"), 65536);
    for size in [65535, 65536, 65537] {
        f.push(
            &format!("limit-65536-runtime-{size}"),
            0,
            None,
            &init(&vec![0; size]),
            GAS,
            size <= 65536,
            Some(if size <= 65536 { size } else { 0 }),
        );
    }
    f.finish(vec![0, 1, 2, 3]);
}
