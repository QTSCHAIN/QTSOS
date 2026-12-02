#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/history.rs"]
mod fixture;
use qtsos_chain::{CallRequest, Chain, Error};
use qtsos_protocol::{Address, U256};

#[test]
fn window_persists_rolls_and_never_resurrects_pruned_states() {
    let root = tempfile::tempdir().unwrap();
    let (_, spec, blocks) = executed::transfers();
    let sender = common::address(&common::keys(5)[0]);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    assert_eq!(chain.state_history().window_blocks, 1);
    assert_eq!(chain.info().unwrap().schema_version, 2);
    chain.configure_state_history(3).unwrap();
    chain.import(&blocks[0]).unwrap();
    chain.import(&blocks[1]).unwrap();
    assert_eq!(
        chain
            .state_at(0)
            .unwrap()
            .account_info(sender)
            .unwrap()
            .unwrap()
            .nonce,
        0
    );
    assert_eq!(
        chain
            .state_at(1)
            .unwrap()
            .account_info(sender)
            .unwrap()
            .unwrap()
            .nonce,
        1
    );
    chain.import(&blocks[2]).unwrap();
    assert!(matches!(
        chain.state_at(0),
        Err(Error::StateUnavailable { earliest: 1, .. })
    ));
    assert_eq!(chain.state_history().available_states, 3);
    let before = serde_json::to_value(chain.state_history()).unwrap();
    assert!(chain.import(&blocks[2]).is_err());
    assert_eq!(before, serde_json::to_value(chain.state_history()).unwrap());
    let report = chain.prune_state().unwrap();
    assert!(report["deletedNodes"].as_u64().unwrap() > 0);
    drop(chain);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    assert_eq!(chain.state_history().window_blocks, 3);
    for h in 1..=3 {
        assert_eq!(
            chain
                .state_at(h)
                .unwrap()
                .account_info(sender)
                .unwrap()
                .unwrap()
                .nonce,
            h
        );
        assert_eq!(
            chain
                .state_at(h)
                .unwrap()
                .account_info(Address::with_last_byte(0x50))
                .unwrap()
                .unwrap()
                .balance,
            U256::from(h * 1000)
        );
    }
    chain.configure_state_history(2).unwrap();
    assert!(chain.state_at(1).is_err());
    chain.prune_state().unwrap();
    chain.configure_state_history(20).unwrap();
    assert_eq!(chain.state_history().earliest_available_block, 2);
    assert!(chain.state_at(1).is_err());
    assert!(chain.state_at(4).is_err());
    assert!(chain.configure_state_history(0).is_err());
    assert!(chain.configure_state_history(100001).is_err());
    chain.configure_state_history(1).unwrap();
    chain.prune_state().unwrap();
    assert_eq!(chain.info().unwrap().schema_version, 2);
    drop(chain);
    let chain = Chain::open(root.path(), spec).unwrap();
    assert_eq!(chain.state_history().window_blocks, 1);
    assert!(chain.state_at(2).is_err());
    assert_eq!(chain.block(0).unwrap().header.number, 0);
    assert!(!chain.receipts(1).unwrap().is_empty());
    chain.audit().unwrap();
}

#[test]
fn enabling_history_on_existing_latest_only_database_starts_at_head() {
    let root = tempfile::tempdir().unwrap();
    let (_, spec, blocks) = executed::transfers();
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    chain.import(&blocks[0]).unwrap();
    chain.prune_state().unwrap();
    chain.configure_state_history(5).unwrap();
    assert_eq!(chain.state_history().earliest_available_block, 1);
    assert!(chain.state_at(0).is_err());
    chain.import(&blocks[1]).unwrap();
    chain.prune_state().unwrap();
    drop(chain);
    let chain = Chain::open(root.path(), spec).unwrap();
    assert_eq!(chain.state_history().available_states, 2);
    assert!(chain.state_at(1).is_ok());
}

#[test]
fn contract_storage_code_and_historical_evm_context_survive_pruning_and_restart() {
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
    let request = CallRequest {
        from: Address::ZERO,
        to: Some(fixture::contract()),
        value: U256::ZERO,
        input: vec![],
        gas: 100000,
        gas_price: None,
        priority_fee: None,
        access_list: vec![],
    };
    for n in 0..=3 {
        let state = chain.state_at(n).unwrap();
        assert_eq!(state.code(fixture::contract()).unwrap(), fixture::code());
        let expected = if n == 0 { 7 } else { n * 11 };
        assert_eq!(
            state.storage(fixture::contract(), U256::ZERO).unwrap(),
            U256::from(expected)
        );
        assert_eq!(
            state
                .account_info(fixture::contract())
                .unwrap()
                .unwrap()
                .balance,
            U256::from(11 * (n * (n + 1) / 2))
        );
        let result = state.call(&request).unwrap();
        assert!(result.success);
        assert_eq!(result.output.len(), 160);
        let words: Vec<U256> = result
            .output
            .chunks_exact(32)
            .map(U256::from_be_slice)
            .collect();
        assert_eq!(words[0], U256::from(expected));
        assert_eq!(words[1], U256::from(n));
        assert_eq!(words[2], U256::from(n * 3));
        assert_eq!(words[3], state.header().base_fee);
        let block_hash = if n <= 1 {
            U256::ZERO
        } else {
            U256::from_be_slice(chain.block(1).unwrap().header.hash().unwrap().as_slice())
        };
        assert_eq!(words[4], block_hash);
    }
    let before = chain.head().state_root;
    let mut write_call = request;
    write_call.input = U256::from(999).to_be_bytes::<32>().to_vec();
    assert!(
        chain
            .state_at(1)
            .unwrap()
            .call(&write_call)
            .unwrap()
            .success
    );
    assert_eq!(chain.head().state_root, before);
    assert_eq!(
        chain
            .state_at(1)
            .unwrap()
            .storage(fixture::contract(), U256::ZERO)
            .unwrap(),
        U256::from(11)
    );
    chain.configure_state_history(2).unwrap();
    chain.prune_state().unwrap();
    assert!(chain.state_at(1).is_err());
    assert_eq!(
        chain
            .state_at(2)
            .unwrap()
            .storage(fixture::contract(), U256::ZERO)
            .unwrap(),
        U256::from(22)
    );
    chain.audit().unwrap();
}

#[test]
fn missing_retained_root_fails_queries_and_aborts_pruning_before_deletion() {
    let root = tempfile::tempdir().unwrap();
    let (_, spec, blocks) = executed::transfers();
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    chain.configure_state_history(3).unwrap();
    for block in &blocks {
        chain.import(block).unwrap();
    }
    drop(chain);
    let rows = |remove: bool| {
        let db = rocksdb::DB::open_default(root.path().join("chain.db")).unwrap();
        if remove {
            let mut key = vec![b'n'];
            key.extend(blocks[0].header.state_root.as_slice());
            db.delete(key).unwrap();
        }
        db.iterator(rocksdb::IteratorMode::Start)
            .map(|row| row.unwrap())
            .collect::<Vec<_>>()
    };
    let before = rows(true);
    let chain = Chain::open(root.path(), spec).unwrap();
    assert!(chain.state_at(1).is_err());
    assert!(chain.prune_state().is_err());
    assert_eq!(
        chain
            .account_info(common::address(&common::keys(5)[0]))
            .unwrap()
            .unwrap()
            .nonce,
        3
    );
    drop(chain);
    assert_eq!(rows(false), before);
}
