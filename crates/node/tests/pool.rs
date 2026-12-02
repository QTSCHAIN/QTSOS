#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_chain::Chain;
use qtsos_node::pool::{PoolConfig, TransactionPool};
use qtsos_protocol::{safe_rlp as r, Address};

#[test]
fn nonce_gaps_replacement_and_revalidation_follow_committed_state() {
    let (_, spec, blocks) = executed::transfers();
    let keys = common::keys(5);
    let dir = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(dir.path(), spec).unwrap();
    let mut pool = TransactionPool::new(PoolConfig::default()).unwrap();
    let recipient = Address::with_last_byte(0x50);
    let future = executed::transfer(&keys[0], 1, 1, recipient, 1000, 21000);
    pool.insert(future, &chain).unwrap();
    assert_eq!(pool.status(&chain).unwrap().queued, 1);
    assert_eq!(pool.status(&chain).unwrap().pending, 0);
    pool.insert(blocks[0].transactions[0].clone(), &chain)
        .unwrap();
    assert_eq!(pool.status(&chain).unwrap().pending, 2);
    let low = executed::transfer(&keys[0], 0, 0, recipient, 2000, 21000);
    assert!(pool
        .insert(low, &chain)
        .unwrap_err()
        .to_string()
        .contains("underpriced"));
    let replacement = executed::sign_transaction(
        0,
        vec![
            r::number(0),
            r::number(2_200_000_000),
            r::number(21000),
            r::bytes(recipient.as_slice()),
            r::number(2000),
            r::bytes(&[]),
        ],
        &keys[0],
        Some(88868),
    );
    pool.insert(replacement, &chain).unwrap();
    assert_eq!(pool.status(&chain).unwrap().pending, 2);
    chain.import(&blocks[0]).unwrap();
    pool.revalidate(&chain).unwrap();
    assert_eq!(pool.status(&chain).unwrap().pending, 1);
    assert_eq!(
        pool.pending_nonce(&chain, common::address(&keys[0]))
            .unwrap(),
        2
    );
}

#[test]
fn pool_enforces_capacity_chain_signature_intrinsic_and_balance_reservations() {
    let keys = common::keys(5);
    let sender = common::address(&keys[0]);
    let to = Address::with_last_byte(0x50);
    let genesis = common::genesis_json(
        &keys,
        serde_json::json!({sender.to_string():{"balance":"42000000000000"}}),
        30000,
    );
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(
        dir.path(),
        qtsos_protocol::ChainSpec::from_json(&genesis).unwrap(),
    )
    .unwrap();
    let mut pool = TransactionPool::new(PoolConfig::default()).unwrap();
    pool.insert(executed::transfer(&keys[0], 0, 0, to, 0, 21000), &chain)
        .unwrap();
    assert!(pool
        .insert(executed::transfer(&keys[0], 0, 1, to, 0, 21000), &chain)
        .unwrap_err()
        .to_string()
        .contains("reserved"));
    assert!(pool.insert(vec![0x80], &chain).is_err());
    assert!(pool
        .insert(executed::transfer(&keys[0], 0, 1, to, 0, 20000), &chain)
        .is_err());
    assert!(pool
        .insert(executed::transfer(&keys[0], 0, 100, to, 0, 21000), &chain)
        .is_err());
    let config = PoolConfig {
        max_transactions: 1,
        ..PoolConfig::default()
    };
    let mut bounded = TransactionPool::new(config).unwrap();
    bounded
        .insert(executed::transfer(&keys[0], 0, 0, to, 0, 21000), &chain)
        .unwrap();
    assert!(bounded
        .insert(executed::transfer(&keys[0], 0, 1, to, 0, 21000), &chain)
        .unwrap_err()
        .to_string()
        .contains("full"));
}

#[test]
fn below_basefee_transactions_are_queued_and_expire_without_advancing_pending_nonce() {
    let (_, spec, _) = executed::transfers();
    let keys = common::keys(5);
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(dir.path(), spec).unwrap();
    let config = PoolConfig {
        lifetime: std::time::Duration::from_millis(20),
        ..PoolConfig::default()
    };
    let mut pool = TransactionPool::new(config).unwrap();
    let fields = vec![
        r::number(0),
        r::number(500_000_000),
        r::number(21000),
        r::bytes(Address::with_last_byte(0x50).as_slice()),
        r::number(0),
        r::bytes(&[]),
    ];
    pool.insert(
        executed::sign_transaction(0, fields, &keys[0], Some(88868)),
        &chain,
    )
    .unwrap();
    assert_eq!(pool.status(&chain).unwrap().queued, 1);
    assert_eq!(pool.status(&chain).unwrap().pending, 0);
    assert_eq!(
        pool.pending_nonce(&chain, common::address(&keys[0]))
            .unwrap(),
        0
    );
    std::thread::sleep(std::time::Duration::from_millis(30));
    pool.revalidate(&chain).unwrap();
    assert_eq!(pool.status(&chain).unwrap().bytes, 0);
    assert_eq!(pool.status(&chain).unwrap().queued, 0);
}

#[test]
fn durable_pool_keeps_replacements_and_discards_transactions_already_committed_at_restart() {
    let (_, spec, blocks) = executed::transfers();
    let keys = common::keys(5);
    let dir = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(dir.path().join("chain"), spec).unwrap();
    let journal = dir.path().join("pool");
    let mut pool = TransactionPool::open(PoolConfig::default(), &journal, &chain).unwrap();
    let raw = blocks[0].transactions[0].clone();
    let mined = qtsos_protocol::keccak256(&raw);
    pool.insert(raw, &chain).unwrap();
    let future = executed::transfer(&keys[0], 0, 2, Address::with_last_byte(0x50), 1000, 21000);
    let old = qtsos_protocol::keccak256(&future);
    pool.insert(future, &chain).unwrap();
    let replacement = executed::sign_transaction(
        0,
        vec![
            r::number(2),
            r::number(2_400_000_000),
            r::number(21000),
            r::bytes(Address::with_last_byte(0x50).as_slice()),
            r::number(2000),
            r::bytes(&[]),
        ],
        &keys[0],
        Some(88868),
    );
    let new = qtsos_protocol::keccak256(&replacement);
    pool.insert(replacement, &chain).unwrap();
    drop(pool);
    let pool = TransactionPool::open(PoolConfig::default(), &journal, &chain).unwrap();
    assert!(pool.get(old).is_none());
    assert!(pool.get(new).is_some());
    assert_eq!(pool.status(&chain).unwrap().pending, 1);
    assert_eq!(pool.status(&chain).unwrap().queued, 1);
    // Simulate a committed chain whose pool cleanup has not run yet.
    chain.import(&blocks[0]).unwrap();
    drop(pool);
    let pool = TransactionPool::open(PoolConfig::default(), &journal, &chain).unwrap();
    assert!(pool.get(mined).is_none());
    assert!(pool.get(new).is_some());
    assert_eq!(pool.status(&chain).unwrap().pending, 0);
    assert_eq!(pool.status(&chain).unwrap().queued, 1);
    drop(pool);
    let pool = TransactionPool::open(PoolConfig::default(), &journal, &chain).unwrap();
    assert!(pool.get(mined).is_none());
    assert!(pool.get(old).is_none());
}

#[test]
fn durable_pool_does_not_reset_expiry_on_restart_and_binds_genesis_identity() {
    let (_, spec, blocks) = executed::transfers();
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(dir.path().join("chain"), spec).unwrap();
    let journal = dir.path().join("pool");
    let config = PoolConfig {
        lifetime: std::time::Duration::from_millis(20),
        ..PoolConfig::default()
    };
    let mut pool = TransactionPool::open(config.clone(), &journal, &chain).unwrap();
    pool.insert(blocks[0].transactions[0].clone(), &chain)
        .unwrap();
    drop(pool);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let pool = TransactionPool::open(config, &journal, &chain).unwrap();
    assert_eq!(pool.status(&chain).unwrap().bytes, 0);
    drop(pool);
    let keys = common::keys(5);
    let foreign = qtsos_protocol::ChainSpec::from_json(&common::genesis_json(
        &keys,
        serde_json::json!({}),
        30000,
    ))
    .unwrap();
    let foreign = Chain::open(dir.path().join("foreign-chain"), foreign).unwrap();
    assert!(
        TransactionPool::open(PoolConfig::default(), &journal, &foreign)
            .err()
            .unwrap()
            .to_string()
            .contains("identity mismatch")
    );
    // Rejected foreign-chain access must not change the journal identity.
    assert!(TransactionPool::open(PoolConfig::default(), &journal, &chain).is_ok());
}

#[test]
fn durable_pool_sync_wal_survives_process_exit_without_drop() {
    const CHILD: &str = "QTSOS_POOL_EXIT_TEST_ROOT";
    let (_, spec, blocks) = executed::transfers();
    if let Some(root) = std::env::var_os(CHILD) {
        let root = std::path::PathBuf::from(root);
        let chain = Chain::open(root.join("chain"), spec).unwrap();
        let mut pool =
            TransactionPool::open(PoolConfig::default(), root.join("pool"), &chain).unwrap();
        pool.insert(blocks[0].transactions[0].clone(), &chain)
            .unwrap();
        std::process::exit(0);
    }
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "durable_pool_sync_wal_survives_process_exit_without_drop",
            "--nocapture",
        ])
        .env(CHILD, dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let chain = Chain::open(dir.path().join("chain"), spec).unwrap();
    let pool =
        TransactionPool::open(PoolConfig::default(), dir.path().join("pool"), &chain).unwrap();
    assert!(pool
        .get(qtsos_protocol::keccak256(&blocks[0].transactions[0]))
        .is_some());
    assert_eq!(pool.status(&chain).unwrap().pending, 1);
}
