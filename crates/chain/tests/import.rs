#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_chain::Chain;
use qtsos_protocol::{safe_rlp as r, Address, Block, ChainSpec, U256};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

fn fingerprint(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut values = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            for (name, hash) in fingerprint(&path) {
                values.insert(
                    format!("{}/{}", path.file_name().unwrap().to_string_lossy(), name),
                    hash,
                );
            }
        } else {
            values.insert(
                path.file_name().unwrap().to_string_lossy().into_owned(),
                Sha256::digest(fs::read(&path).unwrap()).to_vec(),
            );
        }
    }
    values
}
fn mutate(block: &Block, index: usize, field: Vec<u8>) -> Block {
    let keys = common::keys(5);
    let mut fields = block.header.fields.clone();
    fields[index] = field;
    let header = common::sign(
        &qtsos_protocol::Header::decode(&r::list(&fields)).unwrap(),
        &keys[..4],
    );
    let txs = block
        .transactions
        .iter()
        .map(|tx| {
            if matches!(tx.first(), Some(1 | 2)) {
                r::bytes(tx)
            } else {
                tx.clone()
            }
        })
        .collect::<Vec<_>>();
    Block::decode(&r::list(&[
        header.raw,
        r::list(&txs),
        block.ommers_raw.clone(),
    ]))
    .unwrap()
}

#[test]
fn own_database_executes_all_london_transaction_types_and_reopens() {
    let (_, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qtsos");
    let mut chain = Chain::open(&path, spec.clone()).unwrap();
    assert_eq!(chain.info().unwrap().storage, "QTSOS_CHAIN");
    for block in &blocks {
        let report = chain.import(block).unwrap();
        assert!(report.execution_verified && report.persisted);
        assert_eq!(report.gas_used, 21000);
        assert_eq!(
            chain.receipts(block.header.number).unwrap(),
            vec![executed::receipt((block.header.number - 1) as u8, 21000)]
        );
    }
    let keys = common::keys(5);
    assert_eq!(
        chain
            .account(common::address(&keys[0]))
            .unwrap()
            .unwrap()
            .nonce,
        3
    );
    assert_eq!(
        chain
            .account(Address::with_last_byte(0x50))
            .unwrap()
            .unwrap()
            .balance,
        U256::from(3000)
    );
    assert_eq!(
        chain
            .account(spec.mining_beneficiary.unwrap())
            .unwrap()
            .unwrap()
            .balance,
        U256::from(21000u64) * U256::from(1_125_000_000u64 + 1_234_221_875 + 1_000_000_000)
    );
    assert!(chain.import(&blocks[2]).is_err());
    drop(chain);
    let chain = Chain::open(&path, spec).unwrap();
    assert_eq!(
        chain.head().hash().unwrap(),
        blocks[2].header.hash().unwrap()
    );
    assert_eq!(chain.block(2).unwrap().raw, blocks[1].raw);
    assert!(!path.join("DATABASE_METADATA.json").exists());
}

#[test]
fn mismatched_execution_outputs_never_commit_or_advance_head() {
    let (_, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(dir.path(), spec.clone()).unwrap();
    for (index, value, reason) in [
        (3, r::bytes(&[0; 32]), "stateRoot"),
        (5, r::bytes(&[0; 32]), "receiptsRoot"),
        (6, r::bytes(&[0xff; 256]), "logsBloom"),
        (10, r::number(20999), "gasUsed"),
    ] {
        let bad = mutate(&blocks[0], index, value);
        let err = chain.import(&bad).err().unwrap().to_string();
        assert!(err.contains(reason), "{err}");
        assert_eq!(chain.head().number, 0);
        assert_eq!(
            chain
                .account(common::address(&common::keys(5)[0]))
                .unwrap()
                .unwrap()
                .nonce,
            0
        );
        assert!(chain.block(1).is_err());
    }
    drop(chain);
    let mut chain = Chain::open(dir.path(), spec).unwrap();
    assert_eq!(chain.head().number, 0);
    chain.import(&blocks[0]).unwrap();
}

#[test]
fn invalid_second_transaction_rolls_back_the_whole_block_and_vote() {
    let (_, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(dir.path(), spec.clone()).unwrap();
    let keys = common::keys(5);
    let second = executed::transfer(&keys[0], 0, 99, Address::with_last_byte(0x50), 1000, 21000);
    let mut bad = executed::executed_block(
        &spec.genesis,
        &keys,
        &[blocks[0].transactions[0].clone(), second],
        &spec.alloc,
        &[],
        42000,
    );
    let mut extra = qtsos_protocol::shieldbft::ExtraData::decode(&bad.header.extra_data).unwrap();
    extra.vote = Some(qtsos_protocol::shieldbft::Vote {
        recipient: Address::with_last_byte(0x99),
        add: true,
    });
    let header = common::sign(
        &qtsos_protocol::Header::decode(&bad.header.with_extra(&extra.encode())).unwrap(),
        &keys[..4],
    );
    let root = r::decode(&bad.raw).unwrap();
    let f = root.list().unwrap();
    bad = Block::decode(&r::list(&[
        header.raw,
        f[1].raw.to_vec(),
        f[2].raw.to_vec(),
    ]))
    .unwrap();
    assert!(chain
        .import(&bad)
        .err()
        .unwrap()
        .to_string()
        .to_lowercase()
        .contains("nonce"));
    assert_eq!(chain.head().number, 0);
    assert!(chain
        .account(Address::with_last_byte(0x50))
        .unwrap()
        .is_none());
    chain.import(&blocks[0]).unwrap();
    drop(chain);
    assert_eq!(Chain::open(dir.path(), spec).unwrap().head().number, 1);
}

#[test]
fn chain_identity_and_foreign_directory_rejected_without_source_changes() {
    let (genesis, spec, _) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("own");
    drop(Chain::open(&path, spec).unwrap());
    let before = fingerprint(&path);
    assert!(Chain::open(path.join("nested"), ChainSpec::from_json(&genesis).unwrap()).is_err());
    assert_eq!(before, fingerprint(&path));
    let mut altered: serde_json::Value = serde_json::from_slice(&genesis).unwrap();
    altered["config"]["qbft"]["miningbeneficiary"] =
        serde_json::json!("0x0000000000000000000000000000000000001001");
    let altered = ChainSpec::from_json(&serde_json::to_vec(&altered).unwrap()).unwrap();
    assert!(Chain::open(&path, altered).is_err());
    assert_eq!(before, fingerprint(&path));
    let besu = dir.path().join("besu");
    fs::create_dir(&besu).unwrap();
    fs::write(
        besu.join("DATABASE_METADATA.json"),
        b"{\"v2\":{\"format\":\"BONSAI\",\"version\":3}}",
    )
    .unwrap();
    let before = fingerprint(&besu);
    let spec = ChainSpec::from_json(&genesis).unwrap();
    assert!(Chain::open(besu.join("qtsos"), spec.clone()).is_err());
    assert_eq!(before, fingerprint(&besu));
    let arbitrary = dir.path().join("arbitrary");
    fs::create_dir(&arbitrary).unwrap();
    fs::write(arbitrary.join("keep"), b"untouched").unwrap();
    assert!(Chain::open(&arbitrary, spec).is_err());
    assert!(!arbitrary.join("chain.db").exists());
}

#[test]
fn sync_wal_recovers_after_process_exit_without_drop() {
    let (_, spec, blocks) = executed::transfers();
    if let Some(path) = std::env::var_os("QTSOS_TEST_CRASH_DIR") {
        let mut chain = Chain::open(path, spec).unwrap();
        chain.import(&blocks[0]).unwrap();
        // Simulate abrupt process termination: skip every RocksDB/Chain destructor.
        std::process::exit(0);
    }
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sync_wal_recovers_after_process_exit_without_drop",
            "--nocapture",
        ])
        .env("QTSOS_TEST_CRASH_DIR", dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut chain = Chain::open(dir.path(), spec).unwrap();
    assert_eq!(chain.head().number, 1);
    assert_eq!(
        chain.receipts(1).unwrap(),
        vec![executed::receipt(0, 21000)]
    );
    assert_eq!(
        chain
            .account(common::address(&common::keys(5)[0]))
            .unwrap()
            .unwrap()
            .nonce,
        1
    );
    chain.import(&blocks[1]).unwrap();
}

#[test]
fn execution_enforces_nonce_balance_base_fee_intrinsic_and_block_gas() {
    let (_, spec, _) = executed::transfers();
    let keys = common::keys(5);
    let dir = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(dir.path(), spec.clone()).unwrap();
    let recipient = Address::with_last_byte(0x50);
    for (nonce, price, gas, value, id, reason) in [
        (1, 2_000_000_000u64, 21000, U256::ZERO, 88868, "Nonce"),
        (
            0,
            2_000_000_000,
            21000,
            U256::MAX,
            88868,
            "transaction 0 invalid",
        ),
        (
            0,
            874_999_999,
            21000,
            U256::ZERO,
            88868,
            "GasPriceLessThanBasefee",
        ),
        (
            0,
            2_000_000_000,
            20000,
            U256::ZERO,
            88868,
            "transaction 0 invalid",
        ),
        (
            0,
            2_000_000_000,
            spec.genesis.gas_limit + 1,
            U256::ZERO,
            88868,
            "remaining block gas",
        ),
        (0, 2_000_000_000, 21000, U256::ZERO, 99, "chain ID mismatch"),
    ] {
        let tx = executed::sign_transaction(
            0,
            vec![
                r::number(nonce),
                r::number(price),
                r::number(gas),
                r::bytes(recipient.as_slice()),
                r::uint(value),
                r::bytes(&[]),
            ],
            &keys[0],
            Some(id),
        );
        let block = executed::executed_block(&spec.genesis, &keys, &[tx], &spec.alloc, &[], 0);
        let err = chain.import(&block).err().unwrap().to_string();
        assert!(err.contains(reason), "expected {reason}; got {err}");
        assert_eq!(chain.head().number, 0);
    }
}

#[test]
fn blockhash_uses_qtsos_canonical_history_after_restart() {
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let first = Address::with_last_byte(0x51);
    let second = Address::with_last_byte(0x52);
    let genesis = common::genesis_json(
        &keys,
        serde_json::json!({
            sender.to_string():{"balance":"1000000000000000000"},
            first.to_string():{"nonce":"0x1","code":"0x60004060005500"},
            second.to_string():{"nonce":"0x1","code":"0x60014060005500"}
        }),
        30000,
    );
    let spec = ChainSpec::from_json(&genesis).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut expected = spec.alloc.clone();
    let mut parent = spec.genesis.clone();
    // 21000 intrinsic + PUSH(3) + BLOCKHASH(20) + PUSH(3) + cold zero->nonzero SSTORE(22100).
    let gas = 43126u64;
    for (nonce, target) in [first, second].into_iter().enumerate() {
        let mut chain = Chain::open(dir.path(), spec.clone()).unwrap();
        let value = U256::from_be_slice(parent.hash().unwrap().as_slice());
        expected
            .get_mut(&target)
            .unwrap()
            .storage
            .insert(U256::ZERO, value);
        let sender = expected.get_mut(&sender).unwrap();
        sender.nonce += 1;
        sender.balance -= U256::from(gas) * U256::from(2_000_000_000u64);
        expected
            .entry(spec.mining_beneficiary.unwrap())
            .or_insert_with(|| executed::empty_account(U256::ZERO))
            .balance +=
            U256::from(gas) * (U256::from(2_000_000_000u64) - parent.next_base_fee().unwrap());
        let tx = executed::sign_transaction(
            0,
            vec![
                r::number(nonce as u64),
                r::number(2_000_000_000),
                r::number(100000),
                r::bytes(target.as_slice()),
                r::number(0),
                r::bytes(&[]),
            ],
            &keys[0],
            Some(88868),
        );
        let block = executed::executed_block(
            &parent,
            &keys,
            &[tx],
            &expected,
            &[executed::receipt(0, gas)],
            gas,
        );
        chain.import(&block).unwrap();
        assert_eq!(chain.storage(target, U256::ZERO).unwrap(), value);
        parent = block.header;
    }
}

#[test]
fn persisted_state_corruption_is_detected_on_reopen() {
    let (_, spec, _) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    drop(Chain::open(dir.path(), spec.clone()).unwrap());
    let db = rocksdb::DB::open_default(dir.path().join("chain.db")).unwrap();
    let mut key = vec![b'n'];
    key.extend(spec.genesis.state_root.as_slice());
    db.put(key, [0x80]).unwrap();
    drop(db);
    let error = Chain::open(dir.path(), spec).err().unwrap().to_string();
    assert!(error.contains("persisted state root mismatch"), "{error}");
}

#[test]
fn derived_lookup_indexes_backfill_without_changing_chain_and_detect_bad_locations() {
    let (_, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(dir.path(), spec.clone()).unwrap();
    for block in &blocks {
        chain.import(block).unwrap();
    }
    let hash = qtsos_protocol::keccak256(&blocks[0].transactions[0]);
    drop(chain);
    let db = rocksdb::DB::open_default(dir.path().join("chain.db")).unwrap();
    db.delete(b"qtsos:index-version").unwrap();
    let mut tx_key = vec![b't'];
    tx_key.extend(hash.as_slice());
    db.delete(&tx_key).unwrap();
    drop(db);
    let chain = Chain::open(dir.path(), spec.clone()).unwrap();
    assert_eq!(
        chain
            .transaction_by_hash(hash)
            .unwrap()
            .unwrap()
            .0
            .header
            .number,
        1
    );
    assert_eq!(
        chain
            .block_by_hash(blocks[2].header.hash().unwrap())
            .unwrap()
            .unwrap()
            .header
            .number,
        3
    );
    drop(chain);
    let db = rocksdb::DB::open_default(dir.path().join("chain.db")).unwrap();
    db.put(tx_key, r::list(&[r::number(2), r::number(0)]))
        .unwrap();
    drop(db);
    let chain = Chain::open(dir.path(), spec).unwrap();
    assert!(chain.transaction_by_hash(hash).is_err());
}
