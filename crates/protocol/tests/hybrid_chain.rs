#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/hybrid_chain.rs"]
mod fixture;
use qtsos_protocol::{auth::*, safe_rlp as r};
#[test]
fn authentication_header_codec_matches_independent_rlp_layout_and_rejects_ambiguity() {
    let a = BlockAuthentication {
        parent_root: [1; 48],
        registry_root: [2; 48],
        witnesses: vec![],
    };
    let expected = hex::decode(format!(
        "f86c885154534842303031b0{}b0{}c0",
        "01".repeat(48),
        "02".repeat(48)
    ))
    .unwrap();
    assert_eq!(a.encode().unwrap(), expected);
    assert_eq!(
        BlockAuthentication::decode(&expected)
            .unwrap()
            .registry_root,
        [2; 48]
    );
    for n in 0..expected.len() {
        assert!(BlockAuthentication::decode(&expected[..n]).is_err());
    }
    let mut bad = expected.clone();
    bad.push(0);
    assert!(BlockAuthentication::decode(&bad).is_err());
    let mut bad = expected.clone();
    bad[3] ^= 1;
    assert!(BlockAuthentication::decode(&bad).is_err());
    assert!(BlockAuthentication::decode(&vec![0; MAX_BLOCK_AUTH_BYTES + 1]).is_err());
    let w = CompactWitness {
        index: 1,
        from: 0,
        until: 100,
        epoch: 1,
        signature: vec![0; 3309],
    };
    let mut a = a;
    a.witnesses = vec![w.clone(), w.clone()];
    assert!(a.encode().is_err());
    a.witnesses = vec![w; 17];
    assert!(a.encode().is_err());
    a.witnesses.truncate(1);
    a.witnesses[0].signature.pop();
    assert!(a.encode().is_err());
    let malformed = r::list(&[
        r::bytes(b"QTSHB001"),
        r::bytes(&[1; 47]),
        r::bytes(&[2; 48]),
        r::list(&[]),
    ]);
    assert!(BlockAuthentication::decode(&malformed).is_err());
}
#[test]
fn bootstrap_registry_is_bound_to_genesis_and_cannot_be_replaced_with_an_unsigned_snapshot() {
    let spec = fixture::spec(2);
    let config = spec.hybrid.clone().unwrap();
    let mut registry = KeyRegistry::from_genesis(
        ChainIdentity {
            genesis_hash: spec.genesis.hash().unwrap(),
            chain_id: spec.chain_id,
        },
        config.genesis_keys.clone(),
    )
    .unwrap();
    assert_eq!(
        KeyRegistry::from_json(&registry.to_json().unwrap())
            .unwrap()
            .digest()
            .unwrap(),
        registry.digest().unwrap()
    );
    let mut invalid = config.clone();
    invalid.activation_height = 0;
    assert!(invalid.validate().is_err());
    invalid = config.clone();
    invalid.genesis_keys.push(invalid.genesis_keys[0].clone());
    assert!(invalid.validate().is_err());
    let binding = fixture::binding(&spec, 1, 2, 3, &fixture::pq(13), Some(&fixture::pq(11)));
    registry.apply(binding, 1).unwrap();
    assert_eq!(registry.key_at(fixture::address(1), 2).unwrap().0, 1);
    assert_eq!(registry.key_at(fixture::address(1), 3).unwrap().0, 2);
    let mut malformed = spec;
    malformed.hybrid = None;
    assert!(qtsos_protocol::QbftVerifier::new(malformed).is_err());
}
