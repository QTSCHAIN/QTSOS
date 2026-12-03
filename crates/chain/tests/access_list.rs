#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/access_list.rs"]
mod fixture;
use qtsos_chain::{Chain, Error};
use qtsos_protocol::{keccak256, safe_rlp as r, Address, B256, U256};

#[test]
fn london_storage_and_balance_gas_match_literals_and_returned_list_reexecution() {
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path(), fixture::spec(None)).unwrap();
    let state = chain.state_at(0).unwrap();
    let before = chain.head().state_root;
    for (contract, expected, gas) in [
        (0x70, vec![(fixture::addr(0x70), vec![B256::ZERO])], 25405),
        (0x72, vec![(fixture::addr(0x90), vec![])], 23505),
    ] {
        let mut request = fixture::request(Some(fixture::addr(contract)));
        let result = state.create_access_list(&request, None).unwrap();
        assert_eq!(result.access_list, expected);
        assert_eq!(result.gas_used, gas);
        assert!(result.error.is_none());
        request.access_list = result.access_list;
        assert_eq!(state.call(&request).unwrap().gas_used, gas);
    }
    assert!(state
        .create_access_list(&fixture::request(Some(fixture::addr(0x76))), None)
        .unwrap()
        .access_list
        .is_empty());
    let mut request = fixture::request(Some(fixture::addr(0x70)));
    request.access_list = vec![
        (fixture::addr(0x90), vec![]),
        (fixture::sender(), vec![]),
        (fixture::addr(1), vec![]),
        (fixture::addr(0x70), vec![B256::ZERO, B256::ZERO]),
    ];
    let result = state.create_access_list(&request, None).unwrap();
    assert_eq!(
        result.access_list,
        vec![
            (fixture::addr(0x70), vec![B256::ZERO]),
            (fixture::addr(0x90), vec![])
        ]
    );
    assert_eq!(chain.head().state_root, before);
    chain.audit().unwrap();
}

#[test]
fn callcode_delegatecall_reverts_selfdestruct_and_coinbase_are_traced_without_committing() {
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path(), fixture::spec(None)).unwrap();
    let state = chain.state_at(0).unwrap();
    for (op, expected) in [
        (0x7a, vec![(fixture::addr(0x70), vec![B256::ZERO])]),
        (
            0x7b,
            vec![
                (fixture::addr(0x70), vec![]),
                (fixture::addr(0x7b), vec![B256::ZERO]),
            ],
        ),
        (
            0x7c,
            vec![
                (fixture::addr(0x70), vec![]),
                (fixture::addr(0x7c), vec![B256::ZERO]),
            ],
        ),
        (0x7d, vec![(fixture::addr(0x70), vec![B256::ZERO])]),
        (
            0x75,
            vec![
                (fixture::addr(0x74), vec![]),
                (fixture::addr(0x75), vec![B256::ZERO]),
            ],
        ),
        (0x77, vec![(fixture::addr(0x90), vec![])]),
        (
            0x7e,
            vec![(
                Address::from_slice(
                    &hex::decode("0000000000000000000000000000000000001000").unwrap(),
                ),
                vec![],
            )],
        ),
    ] {
        let mut request = fixture::request(Some(fixture::addr(op)));
        let result = state.create_access_list(&request, None).unwrap();
        assert_eq!(result.access_list, expected, "contract {op:#x}");
        assert!(result.error.is_none());
        request.access_list = result.access_list;
        assert_eq!(state.call(&request).unwrap().gas_used, result.gas_used);
    }
    let reverted = state
        .create_access_list(&fixture::request(Some(fixture::addr(0x74))), None)
        .unwrap();
    assert_eq!(reverted.error.as_deref(), Some("execution reverted"));
    assert_eq!(
        reverted.access_list,
        vec![(fixture::addr(0x74), vec![B256::ZERO])]
    );
    let stored = state.storage(fixture::addr(0x71), U256::ZERO).unwrap();
    assert!(state
        .create_access_list(&fixture::request(Some(fixture::addr(0x71))), None)
        .unwrap()
        .error
        .is_none());
    assert_eq!(
        state.storage(fixture::addr(0x71), U256::ZERO).unwrap(),
        stored
    );
    assert_eq!(
        state
            .account_info(fixture::addr(0x90))
            .unwrap()
            .unwrap()
            .balance,
        U256::from(99)
    );
    assert!(!state.code(fixture::addr(0x77)).unwrap().is_empty());
    chain.audit().unwrap();
}

#[test]
fn constructor_nonce_and_historical_accesses_use_disposable_snapshot_state() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec(None);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    chain.configure_state_history(2).unwrap();
    let raw = executed::sign_transaction(
        0,
        vec![
            r::number(0),
            r::number(2_000_000_000),
            r::number(100000),
            r::bytes(fixture::addr(0x78).as_slice()),
            r::number(0),
            r::bytes(&U256::from(0x91).to_be_bytes::<32>()),
        ],
        &common::keys(5)[0],
        Some(88868),
    );
    fixture::import_signed(&mut chain, raw);
    chain.prune_state().unwrap();
    drop(chain);
    let chain = Chain::open(root.path(), spec).unwrap();
    for (height, account) in [(0, 0x90), (1, 0x91)] {
        let state = chain.state_at(height).unwrap();
        let result = state
            .create_access_list(&fixture::request(Some(fixture::addr(0x78))), None)
            .unwrap();
        assert_eq!(
            result.access_list,
            vec![
                (fixture::addr(0x78), vec![B256::ZERO]),
                (fixture::addr(account), vec![])
            ]
        );
    }
    let state = chain.state_at(1).unwrap();
    let mut request = fixture::request(None);
    request.input = hex::decode("602a60005500").unwrap();
    let result = state.create_access_list(&request, Some(7)).unwrap();
    let digest = keccak256(r::list(&[
        r::bytes(fixture::sender().as_slice()),
        r::number(7),
    ]));
    let created = Address::from_slice(&digest.as_slice()[12..]);
    assert_eq!(result.access_list, vec![(created, vec![B256::ZERO])]);
    assert_eq!(result.gas_used, 77378);
    assert!(result.error.is_none());
    assert!(chain.account_info(created).unwrap().is_none());
    assert_eq!(
        chain
            .account_info(fixture::sender())
            .unwrap()
            .unwrap()
            .nonce,
        1
    );
    chain.audit().unwrap();
}

#[test]
fn resource_nonconvergence_and_value_errors_never_return_an_incomplete_success() {
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path(), fixture::spec(None)).unwrap();
    let state = chain.state_at(0).unwrap();
    assert!(matches!(
        state.create_access_list(&fixture::request(Some(fixture::addr(0x79))), None),
        Err(Error::LimitExceeded(_))
    ));
    let mut request = fixture::request(Some(fixture::addr(0x70)));
    request.access_list = vec![(fixture::addr(0x90), vec![]); 1025];
    assert!(matches!(
        state.create_access_list(&request, None),
        Err(Error::LimitExceeded(_))
    ));
    request.access_list = vec![(fixture::addr(0x90), vec![B256::ZERO; 4097])];
    assert!(matches!(
        state.create_access_list(&request, None),
        Err(Error::LimitExceeded(_))
    ));
    request.access_list.clear();
    request.gas = 5_000_001;
    assert!(matches!(
        state.create_access_list(&request, None),
        Err(Error::LimitExceeded(_))
    ));
    request.gas = 100000;
    request.input = vec![0; 131073];
    assert!(matches!(
        state.create_access_list(&request, None),
        Err(Error::LimitExceeded(_))
    ));
    request.input.clear();
    request.from = Address::ZERO;
    request.value = U256::from(1);
    assert!(state.create_access_list(&request, None).is_err());
    chain.audit().unwrap();
    let mut code = Vec::new();
    for n in 0..1025u64 {
        let mut bytes = [0u8; 20];
        bytes[12..].copy_from_slice(&(n + 0x2000).to_be_bytes());
        code.push(0x73);
        code.extend(bytes);
        code.extend([0x31, 0x50]);
    }
    code.push(0);
    let large = tempfile::tempdir().unwrap();
    let large = Chain::open(
        large.path(),
        fixture::spec(Some((fixture::addr(0x80), code))),
    )
    .unwrap();
    let mut request = fixture::request(Some(fixture::addr(0x80)));
    request.gas = 5_000_000;
    assert!(matches!(
        large
            .state_at(0)
            .unwrap()
            .create_access_list(&request, None),
        Err(Error::LimitExceeded(_))
    ));
}
