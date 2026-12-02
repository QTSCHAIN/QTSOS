#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_chain::Chain;
use qtsos_protocol::{safe_rlp as r, Block, ChainSpec};
use serde_json::json;
use std::{fs, process::Command};

#[test]
fn offline_cli_reexecutes_from_allocation_and_publishes_only_complete_history() {
    let dir = tempfile::tempdir().unwrap();
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let genesis = common::genesis_json(
        &keys,
        json!({sender.to_string():{"balance":"0x1000000000000000000"}}),
        30000,
    );
    let spec = ChainSpec::from_json(&genesis).unwrap();
    let mut producer = Chain::open(dir.path().join("producer"), spec.clone()).unwrap();
    let genesis_block = producer.block(0).unwrap();
    let tx = executed::transfer(&keys[0], 2, 0, common::address(&keys[1]), 17, 21000);
    let proposal = producer
        .build_proposal(sender, 0, 3, None, vec![tx])
        .unwrap();
    let signed = common::sign(&proposal.header, &keys[..4]);
    let one = qtsos_chain::replace_round(
        &proposal,
        0,
        qtsos_protocol::shieldbft::ExtraData::decode(&signed.extra_data)
            .unwrap()
            .seals,
    )
    .unwrap();
    producer.import(&one).unwrap();
    fs::write(dir.path().join("genesis.json"), genesis).unwrap();
    let mut raw = genesis_block.raw.clone();
    raw.extend_from_slice(&one.raw);
    let source = dir.path().join("history.rlp");
    fs::write(&source, &raw).unwrap();
    let run = |name: &str, expected: u64, hash: String, cap: usize| {
        Command::new(env!("CARGO_BIN_EXE_qtsos"))
            .args([
                "replay",
                "--genesis",
                dir.path().join("genesis.json").to_str().unwrap(),
                "--blocks",
                source.to_str().unwrap(),
                "--chain-dir",
                dir.path().join(name).to_str().unwrap(),
                "--expected-head-number",
                &expected.to_string(),
                "--expected-head-hash",
                &hash,
                "--max-block-bytes",
                &cap.to_string(),
            ])
            .output()
            .unwrap()
    };
    let hash = one.header.hash().unwrap().to_string();
    let ok = run("output", 1, hash.clone(), 1024 * 1024);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(report["reexecutedHistory"], true);
    assert_eq!(report["blocksIncludingGenesis"], 2);
    assert_eq!(report["transactions"], 1);
    assert_eq!(report["sourceBytes"], raw.len());
    let replayed = Chain::open(dir.path().join("output"), spec.clone()).unwrap();
    assert_eq!(replayed.receipts(1).unwrap(), producer.receipts(1).unwrap());
    assert_eq!(replayed.account(sender).unwrap().unwrap().nonce, 1);
    assert!(!run("output", 1, hash.clone(), 1024 * 1024).status.success());
    assert!(!run("short", 2, hash.clone(), 1024 * 1024).status.success());
    assert!(!dir.path().join("short").exists());
    assert!(!run("limited", 1, hash.clone(), 10).status.success());
    assert!(!dir.path().join("limited").exists());
    assert!(!run(
        "extra",
        0,
        spec.genesis.hash().unwrap().to_string(),
        1024 * 1024
    )
    .status
    .success());
    assert!(!run(
        "wrong",
        1,
        spec.genesis.hash().unwrap().to_string(),
        1024 * 1024
    )
    .status
    .success());
    assert_eq!(fs::read(&source).unwrap(), raw);
    // Valid signatures over a dishonest state root must still fail execution.
    let mut fields = one.header.fields.clone();
    fields[3] = r::bytes(spec.genesis.state_root.as_slice());
    let header = common::sign(
        &qtsos_protocol::Header::decode(&r::list(&fields)).unwrap(),
        &keys[..4],
    );
    let bad = Block::decode(&r::list(&[
        header.raw,
        r::list(
            &one.transactions
                .iter()
                .map(|v| r::bytes(v))
                .collect::<Vec<_>>(),
        ),
        r::list(&[]),
    ]))
    .unwrap();
    fs::write(&source, [genesis_block.raw.clone(), bad.raw].concat()).unwrap();
    let failure = run(
        "bad-root",
        1,
        bad.header.hash().unwrap().to_string(),
        1024 * 1024,
    );
    assert!(!failure.status.success());
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains("stateRoot"),
        "{}",
        String::from_utf8_lossy(&failure.stderr)
    );
    assert!(!dir.path().join("bad-root").exists());
    fs::write(&source, &raw[..raw.len() - 1]).unwrap();
    assert!(!run("truncated", 1, hash, 1024 * 1024).status.success());
    assert!(!dir.path().join("truncated").exists());
}

#[test]
fn streaming_decoder_bounds_untrusted_lengths_and_rejects_malformed_framing() {
    use qtsos_node::replay::{BlockStream, ReplayLimits};
    for bytes in [
        vec![0x80],
        vec![0xf8],
        vec![0xf8, 0],
        vec![0xf8, 1, 0xc0],
        vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        vec![0xfa, 0x40, 0, 0],
        vec![0xf8, 56, 0xc0],
    ] {
        let mut stream = BlockStream::new(
            bytes.as_slice(),
            ReplayLimits {
                max_block_bytes: 1024,
                max_source_bytes: 2048,
            },
        )
        .unwrap();
        assert!(stream.next_block().is_err(), "accepted {bytes:?}");
    }
    let mut empty = BlockStream::new([].as_slice(), ReplayLimits::default()).unwrap();
    assert!(empty.next_block().unwrap().is_none());
    assert!(BlockStream::new(
        [].as_slice(),
        ReplayLimits {
            max_block_bytes: 0,
            max_source_bytes: 1
        }
    )
    .is_err());
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let raw = r::list(&[spec.genesis.raw, r::list(&[]), r::list(&[])]);
    let mut stream = BlockStream::new(
        raw.as_slice(),
        ReplayLimits {
            max_block_bytes: 1024 * 1024,
            max_source_bytes: (raw.len() - 1) as u64,
        },
    )
    .unwrap();
    assert!(stream.next_block().is_err());
}
