#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use qtsos_protocol::{
    auth::AuthenticationPolicy,
    keccak256, safe_rlp as r,
    shieldbft::{ExtraData, Vote},
    Address, ChainSpec, ConsensusVerifier, Header, QbftVerifier, U256,
};
use serde_json::json;

#[test]
fn shieldbft_alias_preserves_profile_identity_and_commit_certificate_validation() {
    let keys = common::keys(5);
    let spec = ChainSpec::from_json(&common::genesis_json(&keys, json!({}), 30000)).unwrap();
    let block = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    let mut legacy = qtsos_protocol::qbft::select_engine("qbft", spec.clone()).unwrap();
    let mut branded = qtsos_protocol::shieldbft::select_engine("shieldbft", spec.clone()).unwrap();
    assert_eq!(branded.engine_id(), "besu-26.2-qbft-london-v1");
    assert_eq!(legacy.engine_id(), branded.engine_id());
    let old = legacy.verify_next(&spec.genesis, &block).unwrap();
    let new = branded.verify_next(&spec.genesis, &block).unwrap();
    assert_eq!(old.hash, new.hash);
    assert_eq!(new.required_commits, 4);
    assert_eq!(old.commit_signers, new.commit_signers);
    assert_eq!(old.scope, new.scope);
    let insufficient = common::block(
        &spec.genesis,
        &keys,
        &keys[..3],
        common::address(&keys[0]),
        None,
        0,
    );
    for name in ["shieldbft", "qbft"] {
        assert!(qtsos_protocol::shieldbft::select_engine(name, spec.clone())
            .unwrap()
            .verify_next(&spec.genesis, &insufficient)
            .is_err());
    }
}

#[test]
fn official_besu_codec_golden() {
    let v: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/shieldbft-header-reference.json"
    ))
    .unwrap();
    let raw = qtsos_protocol::decode_hex(v["raw_extra_data"].as_str().unwrap(), 4096).unwrap();
    let extra = ExtraData::decode(&raw).unwrap();
    assert_eq!(extra.round, v["expected"]["round"].as_u64().unwrap());
    assert_eq!(extra.validators[0], Address::with_last_byte(1));
    assert_eq!(extra.validators[1], Address::with_last_byte(2));
    assert_eq!(
        extra.vote,
        Some(Vote {
            recipient: Address::with_last_byte(1),
            add: true
        })
    );
    assert_eq!(
        extra.vanity,
        qtsos_protocol::decode_hex(v["expected"]["vanity"].as_str().unwrap(), 32).unwrap()
    );
    for (n, seal) in extra.seals.iter().enumerate() {
        assert_eq!(
            seal,
            &qtsos_protocol::decode_hex(v["expected"]["seals"][n]["encoded"].as_str().unwrap(), 65)
                .unwrap()
        );
    }
    assert_eq!(extra.encode(), raw);
}
#[test]
fn five_validators_need_four_distinct_commits() {
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let parent = spec.genesis.clone();
    for count in [3, 4, 5] {
        let mut verifier = QbftVerifier::new(spec.clone()).unwrap();
        let b = common::block(
            &parent,
            &keys,
            &keys[..count],
            common::address(&keys[0]),
            None,
            0,
        );
        assert_eq!(verifier.verify_next(&parent, &b).is_ok(), count >= 4);
    }
    let mut duplicate = keys[..3].to_vec();
    duplicate.push(keys[0].clone());
    let b = common::block(
        &parent,
        &keys,
        &duplicate,
        common::address(&keys[0]),
        None,
        0,
    );
    assert!(QbftVerifier::new(spec)
        .unwrap()
        .verify_next(&parent, &b)
        .is_err());
}
#[test]
fn outsider_and_modified_signature_are_rejected_without_mutation() {
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let mut v = QbftVerifier::new(spec.clone()).unwrap();
    let before = v.snapshot.clone();
    let outsiders = common::keys(7);
    let b = common::block(
        &spec.genesis,
        &keys,
        &outsiders,
        common::address(&keys[0]),
        None,
        0,
    );
    assert!(v.verify_next(&spec.genesis, &b).is_err());
    assert_eq!(v.snapshot, before);
    let mut b = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    let mut extra = ExtraData::decode(&b.header.extra_data).unwrap();
    extra.seals[0][64] = 27;
    b.header = Header::decode(&b.header.with_extra(&extra.encode())).unwrap();
    assert!(v.verify_next(&spec.genesis, &b).is_err());
}
#[test]
fn block_and_commit_hashes_have_distinct_round_semantics() {
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let a = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    let b = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        3,
    );
    assert_eq!(a.header.hash().unwrap(), b.header.hash().unwrap());
    assert_ne!(
        a.header.commit_digest().unwrap(),
        b.header.commit_digest().unwrap()
    );
    assert_ne!(a.header.hash().unwrap(), keccak256(&a.header.raw));
    let mut f = a.header.fields.clone();
    f[8] = r::number(0);
    let genesis = Header::decode(&r::list(&f)).unwrap();
    assert_eq!(genesis.hash().unwrap(), keccak256(&genesis.raw));
}
#[test]
fn continuity_period_gas_and_body_tampering_rejected() {
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let good = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    for (field, value) in [
        (0, r::bytes(&[7; 32])),
        (8, r::number(2)),
        (11, r::number(2)),
        (9, r::number(1)),
        (10, r::number(40_000_000)),
        (7, r::uint(U256::from(2))),
        (4, r::bytes(&[1; 32])),
    ] {
        let b = common::change_field(&good, field, value, &keys[..4]);
        assert!(
            QbftVerifier::new(spec.clone())
                .unwrap()
                .verify_next(&spec.genesis, &b)
                .is_err(),
            "field {field}"
        );
    }
}
#[test]
fn votes_take_effect_after_the_block_and_epochs_reset_both_types() {
    let keys = common::keys(5);
    let spec = ChainSpec::from_json(&common::genesis_json(&keys, json!({}), 4)).unwrap();
    let mut v = QbftVerifier::new(spec.clone()).unwrap();
    let mut parent = spec.genesis.clone();
    let new = Address::with_last_byte(99);
    for i in 0..2 {
        let b = common::block(
            &parent,
            &keys,
            &keys[..4],
            common::address(&keys[i]),
            Some(Vote {
                recipient: new,
                add: true,
            }),
            0,
        );
        v.verify_next(&parent, &b).unwrap();
        parent = b.header;
    }
    assert!(!v.snapshot.validators.contains(&new));
    assert_eq!(v.snapshot.add_votes[&new].len(), 2);
    let b = common::block(
        &parent,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        Some(Vote {
            recipient: common::address(&keys[4]),
            add: false,
        }),
        0,
    );
    v.verify_next(&parent, &b).unwrap();
    parent = b.header;
    let b = common::block(
        &parent,
        &keys,
        &keys[..4],
        common::address(&keys[2]),
        Some(Vote {
            recipient: new,
            add: true,
        }),
        0,
    );
    v.verify_next(&parent, &b).unwrap();
    assert!(v.snapshot.add_votes.is_empty());
    assert!(v.snapshot.drop_votes.is_empty());
    assert!(!v.snapshot.validators.contains(&new));
}
#[test]
fn majority_add_changes_next_header_validator_set() {
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let mut v = QbftVerifier::new(spec.clone()).unwrap();
    let mut parent = spec.genesis.clone();
    let new = Address::with_last_byte(99);
    for key in &keys[..3] {
        let b = common::block(
            &parent,
            &keys,
            &keys[..4],
            common::address(key),
            Some(Vote {
                recipient: new,
                add: true,
            }),
            0,
        );
        v.verify_next(&parent, &b).unwrap();
        parent = b.header;
    }
    assert!(v.snapshot.validators.contains(&new));
    let b = common::block(
        &parent,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    assert!(v.verify_next(&parent, &b).is_err());
}
#[test]
fn mandatory_pq_and_unknown_engines_fail_closed() {
    let keys = common::keys(5);
    let spec = common::spec(&keys);
    let b = common::block(
        &spec.genesis,
        &keys,
        &keys[..4],
        common::address(&keys[0]),
        None,
        0,
    );
    let mut v = QbftVerifier::new(spec.clone()).unwrap();
    v.authentication = AuthenticationPolicy::HybridRequired {
        activation_height: 1,
        suite_id: 1,
    };
    assert!(v.verify_next(&spec.genesis, &b).is_err());
    assert!(qtsos_protocol::shieldbft::select_engine("custom", spec).is_err());
}
#[test]
fn supplied_genesis_preserves_besu_basefee_placement() {
    let spec =
        ChainSpec::from_json(include_bytes!("../../../configs/chain-88868.genesis.json")).unwrap();
    assert_eq!(spec.genesis.base_fee, U256::from(1_000_000_000));
    assert_eq!(spec.chain_id, 88868);
    assert_eq!(spec.genesis.gas_limit, 700_000_000);
}
#[test]
fn truncated_and_mutated_official_rlp_never_panics() {
    let v: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/shieldbft-header-reference.json"
    ))
    .unwrap();
    let raw = qtsos_protocol::decode_hex(v["raw_extra_data"].as_str().unwrap(), 4096).unwrap();
    for n in 0..raw.len() {
        assert!(ExtraData::decode(&raw[..n]).is_err());
    }
    for n in 0..raw.len() {
        let mut b = raw.clone();
        b[n] ^= 0xff;
        assert!(std::panic::catch_unwind(|| ExtraData::decode(&b)).is_ok());
    }
}

#[test]
fn high_s_legacy_seals_recover_the_same_identity() {
    let key = k256::ecdsa::SigningKey::from_slice(&{
        let mut k = [0u8; 32];
        k[31] = 1;
        k
    })
    .unwrap();
    let digest = keccak256(b"QTSOS recovery compatibility test");
    let (signature, id) = key.sign_prehash_recoverable(digest.as_slice()).unwrap();
    let mut low = signature.to_bytes().to_vec();
    low.push(id.to_byte());
    let expected: Address = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        .parse()
        .unwrap();
    assert_eq!(
        qtsos_protocol::shieldbft::recover_address(digest, &low).unwrap(),
        expected
    );
    let order = U256::from_str_radix(
        "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141",
        16,
    )
    .unwrap();
    let high_s = order - U256::from_be_slice(&low[32..64]);
    let mut high = low.clone();
    high[32..64].copy_from_slice(&high_s.to_be_bytes::<32>());
    high[64] ^= 1;
    assert_eq!(
        qtsos_protocol::shieldbft::recover_address(digest, &high).unwrap(),
        expected
    );
}

#[test]
fn accelerated_recovery_matches_independent_k256_for_valid_high_s_and_malformed_inputs() {
    use k256::ecdsa::{RecoveryId, Signature, SigningKey, VerifyingKey};
    fn reference(digest: qtsos_protocol::B256, seal: &[u8]) -> Option<Address> {
        if seal.len() != 65 || seal[64] > 1 {
            return None;
        }
        let mut signature = Signature::from_slice(&seal[..64]).ok()?;
        let mut id = seal[64];
        if let Some(low) = signature.normalize_s() {
            signature = low;
            id ^= 1;
        }
        let key = VerifyingKey::recover_from_prehash(
            digest.as_slice(),
            &signature,
            RecoveryId::from_byte(id)?,
        )
        .ok()?;
        let point = key.to_encoded_point(false);
        let hash = keccak256(&point.as_bytes()[1..]);
        Some(Address::from_slice(&hash.as_slice()[12..]))
    }
    let order = U256::from_str_radix(
        "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141",
        16,
    )
    .unwrap();
    // Exercise digest reduction and scalar boundaries that random Keccak digests almost never hit.
    for digest in [
        qtsos_protocol::B256::ZERO,
        qtsos_protocol::B256::repeat_byte(0xff),
        qtsos_protocol::B256::from(order.to_be_bytes::<32>()),
    ] {
        for r in [U256::from(1), order - U256::from(1)] {
            for s in [U256::from(1), order - U256::from(1)] {
                for id in [0, 1] {
                    let mut raw = r.to_be_bytes::<32>().to_vec();
                    raw.extend(s.to_be_bytes::<32>());
                    raw.push(id);
                    assert_eq!(
                        qtsos_protocol::shieldbft::recover_address(digest, &raw).ok(),
                        reference(digest, &raw)
                    );
                }
            }
        }
    }
    for n in 1..=256u64 {
        let key = SigningKey::from_slice(&keccak256(n.to_be_bytes())[..]).unwrap();
        let digest = keccak256([b"QTSOS cross-backend ".as_slice(), &n.to_be_bytes()].concat());
        let (signature, id) = key.sign_prehash_recoverable(digest.as_slice()).unwrap();
        let mut seal = signature.to_bytes().to_vec();
        seal.push(id.to_byte());
        let mut high = seal.clone();
        let s = order - U256::from_be_slice(&seal[32..64]);
        high[32..64].copy_from_slice(&s.to_be_bytes::<32>());
        high[64] ^= 1;
        let mut random = [
            keccak256(seal.as_slice()).as_slice(),
            keccak256(high.as_slice()).as_slice(),
            &[n as u8 % 4],
        ]
        .concat();
        for input in [&seal, &high, &random] {
            assert_eq!(
                qtsos_protocol::shieldbft::recover_address(digest, input).ok(),
                reference(digest, input)
            );
        }
        random[..32].fill(0);
        assert_eq!(
            qtsos_protocol::shieldbft::recover_address(digest, &random).ok(),
            reference(digest, &random)
        );
        random[..32].copy_from_slice(&order.to_be_bytes::<32>());
        assert!(qtsos_protocol::shieldbft::recover_address(digest, &random).is_err());
    }
}

#[test]
fn unsupported_chain_configuration_cannot_be_silently_ignored() {
    let keys = common::keys(5);
    let mut value: serde_json::Value =
        serde_json::from_slice(&common::genesis_json(&keys, json!({}), 30000)).unwrap();
    value["config"]["shanghaiTime"] = json!(0);
    assert!(ChainSpec::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
    value["config"]
        .as_object_mut()
        .unwrap()
        .remove("shanghaiTime");
    value["config"]["qbft"]["validatorcontractaddress"] =
        json!("0x0000000000000000000000000000000000001000");
    assert!(ChainSpec::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
}

#[test]
fn provided_genesis_matches_independent_java_keccak_and_rlp_reference() {
    let value: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/genesis-88868-java-reference.json"
    ))
    .unwrap();
    let spec =
        ChainSpec::from_json(include_bytes!("../../../configs/chain-88868.genesis.json")).unwrap();
    assert_eq!(
        spec.genesis.hash().unwrap().to_string(),
        value["genesis_hash"].as_str().unwrap()
    );
    assert_eq!(
        spec.genesis.state_root.to_string(),
        value["state_root"].as_str().unwrap()
    );
    assert_eq!(
        spec.genesis.raw,
        qtsos_protocol::decode_hex(value["header_rlp"].as_str().unwrap(), 4096).unwrap()
    );
}
