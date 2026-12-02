#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use qtsos_protocol::{keccak256, safe_rlp as r, Address, ChainSpec, U256};
use qtsos_storage_import::{
    BonsaiDb, Error, ACCOUNTS, BLOCKCHAIN, CODE, STORAGE, TRIE, TRIE_LOG, VARIABLES,
};
use rocksdb::{ColumnFamilyDescriptor, Options, DB};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

fn leaf(key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut path = vec![0x20];
    path.extend_from_slice(key);
    r::list(&[r::bytes(&path), r::bytes(value)])
}
fn writable(path: &Path) -> DB {
    let mut o = Options::default();
    o.create_if_missing(true);
    o.create_missing_column_families(true);
    let cfs = [
        BLOCKCHAIN, ACCOUNTS, CODE, STORAGE, TRIE, TRIE_LOG, VARIABLES,
    ]
    .iter()
    .map(|v| ColumnFamilyDescriptor::new(char::from(*v).to_string(), Options::default()));
    DB::open_cf_descriptors(&o, path.join("database"), cfs).unwrap()
}
fn put(db: &DB, cf: u8, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) {
    db.put_cf(
        db.cf_handle(&char::from(cf).to_string()).unwrap(),
        key,
        value,
    )
    .unwrap();
}
fn fixture(full: bool, code_by_hash: bool) -> (tempfile::TempDir, ChainSpec, Address) {
    fixture_with_code(
        full,
        code_by_hash,
        hex::decode("60005460005260206000f3").unwrap(),
    )
}
fn fixture_with_code(
    full: bool,
    code_by_hash: bool,
    code: Vec<u8>,
) -> (tempfile::TempDir, ChainSpec, Address) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("DATABASE_METADATA.json"),
        br#"{"v2":{"format":"BONSAI","version":3}}"#,
    )
    .unwrap();
    let address = Address::with_last_byte(17);
    let keys = common::keys(5);
    let mut alloc = serde_json::Map::new();
    alloc.insert(format!("{address}"),json!({"nonce":"0x1","balance":"0xde0b6b3a7640000","code":format!("0x{}",hex::encode(&code)),"storage":{"0x0":"0x2a"}}));
    let spec = ChainSpec::from_json(&common::genesis_json(&keys, alloc.into(), 30000)).unwrap();
    let ah = keccak256(address);
    let sh = keccak256([0; 32]);
    let storage_leaf = leaf(sh.as_slice(), &r::number(42));
    let storage_root = keccak256(&storage_leaf);
    let account = r::list(&[
        r::number(1),
        r::uint(U256::from(1_000_000_000_000_000_000u64)),
        r::bytes(storage_root.as_slice()),
        r::bytes(keccak256(&code).as_slice()),
    ]);
    let account_leaf = leaf(ah.as_slice(), &account);
    assert_eq!(keccak256(&account_leaf), spec.genesis.state_root);
    let db = writable(dir.path());
    let hash = spec.genesis.hash().unwrap();
    let mut header_key = vec![2];
    header_key.extend_from_slice(hash.as_slice());
    put(&db, BLOCKCHAIN, header_key, &spec.genesis.raw);
    put(
        &db,
        BLOCKCHAIN,
        qtsos_storage_import::numbered_key(5, 0),
        hash,
    );
    let mut body_key = vec![3];
    body_key.extend_from_slice(hash.as_slice());
    put(
        &db,
        BLOCKCHAIN,
        body_key,
        r::list(&[r::list(&[]), r::list(&[])]),
    );
    let mut receipt_key = vec![4];
    receipt_key.extend_from_slice(hash.as_slice());
    put(&db, BLOCKCHAIN, receipt_key, r::list(&[]));
    put(&db, TRIE, b"worldBlockHash", hash);
    put(&db, TRIE, b"worldRoot", spec.genesis.state_root);
    put(&db, TRIE, b"flatDbStatus", [if full { 1 } else { 0 }]);
    put(&db, VARIABLES, b"chainHeadHash", hash);
    put(&db, TRIE, [], account_leaf);
    put(&db, TRIE, ah, storage_leaf);
    put(
        &db,
        CODE,
        if code_by_hash { keccak256(&code) } else { ah },
        &code,
    );
    if full {
        put(&db, ACCOUNTS, ah, account);
        put(
            &db,
            STORAGE,
            [ah.as_slice(), sh.as_slice()].concat(),
            U256::from(42).to_be_bytes::<32>(),
        );
    }
    db.flush().unwrap();
    drop(db);
    (dir, spec, address)
}
fn fingerprint(path: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, path: &Path, out: &mut BTreeMap<String, String>) {
        for e in std::fs::read_dir(path).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(root).unwrap().to_string_lossy().into_owned(),
                    hex::encode(Sha256::digest(std::fs::read(p).unwrap())),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(path, path, &mut out);
    out
}
#[test]
fn native_full_and_partial_read_real_rocksdb_in_both_code_modes() {
    for full in [false, true] {
        for code_by_hash in [false, true] {
            let (dir, spec, a) = fixture(full, code_by_hash);
            let before = fingerprint(dir.path());
            {
                let db = BonsaiDb::open(dir.path(), None).unwrap();
                assert_eq!(
                    db.header(0).unwrap().hash().unwrap(),
                    spec.genesis.hash().unwrap()
                );
                assert_eq!(db.account(a).unwrap().unwrap().nonce, 1);
                assert_eq!(db.storage(a, U256::ZERO).unwrap(), U256::from(42));
                assert_eq!(db.storage(a, U256::from(1)).unwrap(), U256::ZERO);
                assert!(db.account(Address::with_last_byte(99)).unwrap().is_none());
                assert!(!db
                    .code(a, db.account(a).unwrap().unwrap().code_hash)
                    .unwrap()
                    .is_empty());
                db.block(0).unwrap().verify_body().unwrap();
                assert_eq!(db.receipts_raw(0).unwrap(), r::list(&[]));
            }
            assert_eq!(
                before,
                fingerprint(dir.path()),
                "read-only opening must not change source files"
            );
        }
    }
}
#[test]
fn revm_reads_storage_and_does_not_commit() {
    let (dir, spec, a) = fixture(false, false);
    let before = fingerprint(dir.path());
    {
        let db = BonsaiDb::open(dir.path(), None).unwrap();
        let result =
            qtsos_storage_import::execution::call(&db, &spec, Address::ZERO, a, vec![], 100000)
                .unwrap();
        assert!(result.success);
        assert_eq!(result.output, format!("0x{:064x}", 42));
        assert!(!result.persisted);
    }
    assert_eq!(before, fingerprint(dir.path()));
}
#[test]
fn missing_or_corrupt_trie_is_an_error_not_an_empty_account() {
    for corrupt in [false, true] {
        let (dir, _, a) = fixture(false, false);
        let db = writable(dir.path());
        let cf = db.cf_handle(&char::from(TRIE).to_string()).unwrap();
        if corrupt {
            db.put_cf(cf, [], r::list(&[])).unwrap();
        } else {
            db.delete_cf(cf, []).unwrap();
        }
        db.flush().unwrap();
        drop(db);
        let db = BonsaiDb::open(dir.path(), None).unwrap();
        assert!(matches!(
            db.account(a),
            Err(Error::Corrupt(_)) | Err(Error::Unavailable(_))
        ));
    }
}
#[test]
fn unsupported_metadata_and_incomplete_database_do_not_initialize() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("DATABASE_METADATA.json"),
        br#"{"v2":{"format":"BONSAI","version":2}}"#,
    )
    .unwrap();
    let before = fingerprint(dir.path());
    assert!(matches!(
        BonsaiDb::open(dir.path(), None),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(before, fingerprint(dir.path()));
    std::fs::write(
        dir.path().join("DATABASE_METADATA.json"),
        br#"{"v2":{"format":"BONSAI","version":3}}"#,
    )
    .unwrap();
    assert!(BonsaiDb::open(dir.path(), None).is_err());
    assert!(!dir.path().join("database").exists());
}

#[test]
fn coinbase_uses_besu_mining_beneficiary_and_keeps_header_proposer_separate() {
    let (dir, spec, address) =
        fixture_with_code(false, false, hex::decode("4160005260206000f3").unwrap());
    let db = BonsaiDb::open(dir.path(), None).unwrap();
    assert_ne!(
        db.world_header().unwrap().beneficiary,
        spec.mining_beneficiary.unwrap()
    );
    let report =
        qtsos_storage_import::execution::call(&db, &spec, Address::ZERO, address, vec![], 100000)
            .unwrap();
    assert_eq!(report.output, format!("0x{:064x}", 0x1000));
}

#[test]
fn software_version_is_reported_and_unknown_new_layouts_are_refused() {
    let (dir, _, _) = fixture(true, true);
    std::fs::write(
        dir.path().join("VERSION_METADATA.json"),
        br#"{"besuVersion":"26.2.0"}"#,
    )
    .unwrap();
    {
        let db = BonsaiDb::open(dir.path(), None).unwrap();
        assert_eq!(
            db.inspect().unwrap().besu_software_version.as_deref(),
            Some("26.2.0")
        );
    }
    std::fs::write(
        dir.path().join("VERSION_METADATA.json"),
        br#"{"besuVersion":"26.11.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        BonsaiDb::open(dir.path(), None),
        Err(Error::Unsupported(_))
    ));
}

fn compact_path(path: &[u8], leaf: bool) -> Vec<u8> {
    let flag = if leaf { 2 } else { 0 };
    let mut nibbles = if path.len().is_multiple_of(2) {
        vec![flag, 0]
    } else {
        vec![flag + 1]
    };
    nibbles.extend_from_slice(path);
    nibbles
        .chunks_exact(2)
        .map(|pair| pair[0] * 16 + pair[1])
        .collect()
}

#[test]
fn path_trie_extensions_branches_and_inline_children_use_raw_nibble_locations() {
    for inline in [false, true] {
        let (dir, _, _) = fixture(false, false);
        let prefix = [0xfa; 32];
        let shared = vec![0; 63];
        let value = if inline {
            r::number(42)
        } else {
            r::uint(U256::MAX)
        };
        let leaf = r::list(&[r::bytes(&compact_path(&[], true)), r::bytes(&value)]);
        let mut children = vec![r::bytes(&[]); 17];
        children[0] = if inline {
            leaf.clone()
        } else {
            r::bytes(keccak256(&leaf).as_slice())
        };
        children[1] = children[0].clone();
        let branch = r::list(&children);
        let root = r::list(&[
            r::bytes(&compact_path(&shared, false)),
            if inline {
                branch.clone()
            } else {
                r::bytes(keccak256(&branch).as_slice())
            },
        ]);
        let db = writable(dir.path());
        put(&db, TRIE, prefix, &root);
        if !inline {
            put(
                &db,
                TRIE,
                [prefix.as_slice(), shared.as_slice()].concat(),
                &branch,
            );
            for index in [0, 1] {
                let mut location = shared.clone();
                location.push(index);
                put(
                    &db,
                    TRIE,
                    [prefix.as_slice(), location.as_slice()].concat(),
                    &leaf,
                );
            }
        }
        db.flush().unwrap();
        drop(db);
        let db = BonsaiDb::open(dir.path(), None).unwrap();
        assert_eq!(
            qtsos_storage_import::mpt::lookup(
                &db,
                &prefix,
                keccak256(&root),
                qtsos_protocol::B256::ZERO
            )
            .unwrap(),
            Some(value)
        );
        assert_eq!(
            qtsos_storage_import::mpt::lookup(
                &db,
                &prefix,
                keccak256(&root),
                qtsos_protocol::B256::with_last_byte(2)
            )
            .unwrap(),
            None
        );
    }
}
