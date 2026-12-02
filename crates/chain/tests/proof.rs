#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/history.rs"]
mod fixture;
#[path = "../../../tests/common/proof.rs"]
mod reference;
use qtsos_chain::{Chain, Error};
use qtsos_protocol::{keccak256, safe_rlp as r, Address, U256};

#[test]
fn proofs_authenticate_historical_accounts_storage_and_absence_after_pruning() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec();
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    chain.configure_state_history(4).unwrap();
    for n in 0..3 {
        fixture::append(&mut chain, n, (n + 1) * 11);
    }
    chain.prune_state().unwrap();
    drop(chain);
    let mut chain = Chain::open(root.path(), spec).unwrap();
    for height in 0..=3 {
        let state = chain.state_at(height).unwrap();
        for who in [
            fixture::contract(),
            common::address(&common::keys(5)[0]),
            Address::with_last_byte(0x99),
        ] {
            let proof = state
                .proof(who, &[U256::ZERO, U256::from(1), U256::MAX, U256::ZERO])
                .unwrap();
            let leaf = reference::verify(
                state.header().state_root,
                keccak256(who).as_slice(),
                &proof.account_proof,
            )
            .unwrap();
            if who == Address::with_last_byte(0x99) {
                assert!(leaf.is_none());
            } else {
                let raw = leaf.unwrap();
                let node = r::decode(&raw).unwrap();
                let f = node.list().unwrap();
                assert_eq!(f[0].u64().unwrap(), proof.account.nonce);
                assert_eq!(f[1].uint().unwrap(), proof.account.balance);
                assert_eq!(f[2].bytes().unwrap(), proof.account.storage_root.as_slice());
                assert_eq!(f[3].bytes().unwrap(), proof.account.code_hash.as_slice());
            }
            for entry in &proof.storage_proof {
                let value = reference::verify(
                    proof.account.storage_root,
                    keccak256(entry.key.to_be_bytes::<32>()).as_slice(),
                    &entry.proof,
                )
                .unwrap()
                .map(|raw| r::decode(&raw).unwrap().uint().unwrap())
                .unwrap_or_default();
                assert_eq!(value, entry.value);
                assert_eq!(
                    value,
                    if who == fixture::contract() && entry.key == U256::ZERO {
                        U256::from(if height == 0 { 7 } else { height * 11 })
                    } else {
                        U256::ZERO
                    }
                );
            }
            if !proof.account_proof.is_empty() {
                let mut bad = proof.account_proof.clone();
                bad[0][0] ^= 1;
                assert!(reference::verify(
                    state.header().state_root,
                    keccak256(who).as_slice(),
                    &bad
                )
                .is_err());
                assert!(reference::verify(
                    keccak256(b"wrong root"),
                    keccak256(who).as_slice(),
                    &proof.account_proof
                )
                .is_err());
                assert!(reference::verify(
                    state.header().state_root,
                    keccak256(who).as_slice(),
                    &[]
                )
                .is_err());
            }
        }
    }
    assert!(matches!(
        chain
            .state_at(3)
            .unwrap()
            .proof(fixture::contract(), &[U256::ZERO; 257]),
        Err(Error::LimitExceeded(_))
    ));
    assert!(chain
        .state_at(3)
        .unwrap()
        .proof(fixture::contract(), &[U256::ZERO; 256])
        .is_ok());
    chain.configure_state_history(1).unwrap();
    chain.prune_state().unwrap();
    assert!(matches!(
        chain.state_at(1),
        Err(Error::StateUnavailable { .. })
    ));
    chain.audit().unwrap();
}

#[test]
fn empty_trie_proofs_and_reference_inline_extension_paths_verify() {
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path(), common::spec(&common::keys(5))).unwrap();
    let proof = chain
        .state_at(0)
        .unwrap()
        .proof(Address::ZERO, &[U256::ZERO])
        .unwrap();
    assert!(proof.account_proof.is_empty() && proof.storage_proof[0].proof.is_empty());
    assert_eq!(
        reference::verify(
            chain.head().state_root,
            keccak256(Address::ZERO).as_slice(),
            &proof.account_proof
        )
        .unwrap(),
        None
    );
    let leaf = r::list(&[r::bytes(&[0x32]), r::bytes(&[1])]);
    let extension = r::list(&[r::bytes(&[0x11]), leaf.clone()]);
    assert_eq!(
        reference::verify(
            keccak256(&extension),
            &[0x12],
            std::slice::from_ref(&extension)
        )
        .unwrap(),
        Some(vec![1])
    );
    assert_eq!(
        reference::verify(keccak256(&extension), &[0x13], &[extension]).unwrap(),
        None
    );
    let mut branch = vec![r::bytes(&[]); 17];
    branch[1] = leaf;
    let encoded = r::list(&branch);
    assert_eq!(
        reference::verify(keccak256(&encoded), &[0x12], std::slice::from_ref(&encoded)).unwrap(),
        Some(vec![1])
    );
    assert_eq!(
        reference::verify(keccak256(&encoded), &[0x13], &[encoded]).unwrap(),
        None
    );
}

#[test]
fn missing_and_corrupt_storage_nodes_are_errors_instead_of_absence_proofs() {
    for corrupt in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let spec = fixture::spec();
        let chain = Chain::open(root.path(), spec.clone()).unwrap();
        let hash = chain
            .account_info(fixture::contract())
            .unwrap()
            .unwrap()
            .storage_root;
        drop(chain);
        let db = rocksdb::DB::open_default(root.path().join("chain.db")).unwrap();
        let mut key = vec![b'n'];
        key.extend(hash.as_slice());
        if corrupt {
            db.put(key, [0xff]).unwrap();
        } else {
            db.delete(key).unwrap();
        }
        drop(db);
        let chain = Chain::open(root.path(), spec).unwrap();
        assert!(chain
            .state_at(0)
            .unwrap()
            .proof(fixture::contract(), &[U256::ZERO])
            .is_err());
    }
}
