#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/hybrid_chain.rs"]
mod fixture;
use qtsos_chain::{replace_round, Chain};
use qtsos_protocol::{auth::*, shieldbft::ExtraData, Block, Header};
use serde_json::{json, Value};
fn seal(block: &Block) -> Block {
    let header = common::sign(&block.header, &common::keys(1));
    replace_round(
        block,
        0,
        ExtraData::decode(&header.extra_data).unwrap().seals,
    )
    .unwrap()
}
fn build(chain: &Chain, raws: Vec<Vec<u8>>, proofs: Vec<HybridEnvelope>) -> Block {
    seal(
        &chain
            .build_proposal_authenticated(
                fixture::address(1),
                0,
                chain.head().timestamp + 1,
                None,
                raws,
                proofs,
            )
            .unwrap(),
    )
}
fn empty(chain: &mut Chain) {
    let b = build(chain, vec![], vec![]);
    chain.import(&b).unwrap();
}
fn altered(block: &Block, change: impl FnOnce(&mut BlockAuthentication)) -> Block {
    let mut extra = ExtraData::decode(&block.header.extra_data).unwrap();
    let mut auth = BlockAuthentication::decode(extra.hybrid.as_ref().unwrap()).unwrap();
    change(&mut auth);
    extra.hybrid = Some(auth.encode().unwrap());
    extra.seals.clear();
    let header = Header::decode(&block.header.with_extra(&extra.encode())).unwrap();
    let root = qtsos_protocol::safe_rlp::decode(&block.raw).unwrap();
    let fields = root.list().unwrap();
    seal(
        &Block::decode(&qtsos_protocol::safe_rlp::list(&[
            header.raw,
            fields[1].raw.to_vec(),
            fields[2].raw.to_vec(),
        ]))
        .unwrap(),
    )
}
#[test]
fn genesis_profile_is_committed_and_legacy_rules_cannot_accept_its_blocks() {
    let bytes = fixture::genesis(2);
    let spec = fixture::spec(2);
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value["config"]["qtsHybrid"]["activationHeight"] = json!(3);
    assert!(qtsos_protocol::ChainSpec::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
    value = serde_json::from_slice(&bytes).unwrap();
    value["config"].as_object_mut().unwrap().remove("qtsHybrid");
    assert!(qtsos_protocol::ChainSpec::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path(), spec.clone()).unwrap();
    let block = build(&chain, vec![], vec![]);
    let mut extra = ExtraData::decode(&block.header.extra_data).unwrap();
    extra.hybrid = None;
    extra.seals.clear();
    let stripped = Header::decode(&block.header.with_extra(&extra.encode())).unwrap();
    assert!(qtsos_protocol::QbftVerifier::new(spec)
        .unwrap()
        .verify_header(chain.head(), &common::sign(&stripped, &common::keys(1)))
        .is_err());
    assert_eq!(chain.info().unwrap().schema_version, 4);
}
#[test]
fn activation_import_rejects_full_quorum_blocks_with_missing_invalid_or_substituted_witnesses_atomically(
) {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec(2);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    let first = fixture::raw(1, 0, fixture::recipient(), vec![], 2_000_000_000);
    let block = build(&chain, vec![first], vec![]);
    chain.import(&block).unwrap();
    let raw = fixture::raw(1, 1, fixture::recipient(), vec![], 2_000_000_000);
    assert!(chain
        .build_proposal(fixture::address(1), 0, 2, None, vec![raw.clone()])
        .is_err());
    assert!(chain.validate_pool_auth(&raw, None).is_err());
    let env = fixture::envelope(&spec, 1, 1, 1, 100, raw.clone(), &fixture::pq(11));
    let good = build(&chain, vec![raw], vec![env]);
    let root_before = chain.head().state_root;
    let registry_before = chain.hybrid_registry().unwrap().digest().unwrap();
    for bad in [
        altered(&good, |a| a.witnesses.clear()),
        altered(&good, |a| a.witnesses[0].signature[0] ^= 1),
        altered(&good, |a| a.parent_root[0] ^= 1),
        altered(&good, |a| a.registry_root[0] ^= 1),
        altered(&good, |a| a.witnesses[0].until += 1),
    ] {
        assert!(chain.import(&bad).is_err());
        assert_eq!(chain.head().number, 1);
        assert_eq!(chain.head().state_root, root_before);
        assert_eq!(
            chain.hybrid_registry().unwrap().digest().unwrap(),
            registry_before
        );
    }
    chain.import(&good).unwrap();
    chain.audit().unwrap();
    assert_eq!(
        chain
            .account_info(fixture::address(1))
            .unwrap()
            .unwrap()
            .nonce,
        2
    );
    drop(chain);
    let chain = Chain::open(root.path(), spec).unwrap();
    chain.audit().unwrap();
    assert_eq!(chain.head().number, 2);
}
#[test]
fn paid_enrollment_and_rotation_authenticate_the_entire_transaction_and_activate_only_after_commit()
{
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec(1);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    let binding = fixture::binding(&spec, 2, 1, 3, &fixture::pq(12), None);
    let data = registration_input(&binding).unwrap();
    let raw = fixture::raw(2, 0, REGISTRY_ADDRESS, data.clone(), 2_000_000_000);
    let env = fixture::envelope(&spec, 2, 1, 0, 100, raw.clone(), &fixture::pq(12));
    assert!(chain.validate_pool_auth(&raw, None).is_err());
    assert!(chain.validate_pool_auth(&raw, Some(&env)).is_ok());
    let changed = fixture::raw(2, 0, REGISTRY_ADDRESS, data, 3_000_000_000);
    let mut forged = env.clone();
    forged.payload = changed.clone();
    assert!(chain.validate_pool_auth(&changed, Some(&forged)).is_err());
    let block = build(&chain, vec![raw], vec![env]);
    chain.import(&block).unwrap();
    assert!(chain.head().gas_used > 21000);
    assert!(
        chain
            .account_info(fixture::address(2))
            .unwrap()
            .unwrap()
            .balance
            < fixture::funded()
    );
    let raw = fixture::raw(2, 1, fixture::recipient(), vec![], 2_000_000_000);
    let env = fixture::envelope(&spec, 2, 1, 1, 100, raw.clone(), &fixture::pq(12));
    assert!(chain.validate_pool_auth(&raw, Some(&env)).is_err());
    empty(&mut chain);
    assert!(chain.validate_pool_auth(&raw, Some(&env)).is_ok());
    let block = build(&chain, vec![raw], vec![env.clone()]);
    chain.import(&block).unwrap();
    let rotate = fixture::binding(&spec, 2, 2, 5, &fixture::pq(13), Some(&fixture::pq(12)));
    let raw = fixture::raw(
        2,
        2,
        REGISTRY_ADDRESS,
        registration_input(&rotate).unwrap(),
        2_000_000_000,
    );
    let env = fixture::envelope(&spec, 2, 1, 3, 100, raw.clone(), &fixture::pq(12));
    assert!(chain.validate_pool_auth(&raw, None).is_err());
    let block = build(&chain, vec![raw], vec![env]);
    chain.import(&block).unwrap();
    let raw = fixture::raw(2, 3, fixture::recipient(), vec![], 2_000_000_000);
    let old = fixture::envelope(&spec, 2, 1, 3, 100, raw.clone(), &fixture::pq(12));
    let new = fixture::envelope(&spec, 2, 2, 4, 100, raw.clone(), &fixture::pq(13));
    assert!(chain.validate_pool_auth(&raw, Some(&old)).is_err());
    let block = build(&chain, vec![raw], vec![new]);
    chain.import(&block).unwrap();
    chain.configure_state_history(3).unwrap();
    chain.prune_state().unwrap();
    assert_eq!(chain.info().unwrap().schema_version, 5);
    chain.audit().unwrap();
    let digest = chain.hybrid_registry().unwrap().digest().unwrap();
    drop(chain);
    let mut chain = Chain::open(root.path(), spec).unwrap();
    assert_eq!(chain.hybrid_registry().unwrap().digest().unwrap(), digest);
    chain.configure_state_history(1).unwrap();
    assert_eq!(chain.info().unwrap().schema_version, 4);
    chain.audit().unwrap();
}
#[test]
fn corrupted_registry_checkpoint_and_capacity_or_timing_failures_are_not_accepted() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::spec(1);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    empty(&mut chain);
    drop(chain);
    let db = rocksdb::DB::open_default(root.path().join("chain.db")).unwrap();
    let key = b"qtsos:metadata";
    let original = db.get(key).unwrap().unwrap();
    let mut meta: Value = serde_json::from_slice(&original).unwrap();
    let mut registry: Value =
        serde_json::from_str(meta["hybrid_registry"].as_str().unwrap()).unwrap();
    registry["genesis_keys"][0]["publicKey"] =
        json!(format!("0x{}", hex::encode(fixture::pq(99).public_key())));
    meta["hybrid_registry"] = json!(registry.to_string());
    db.put(key, serde_json::to_vec(&meta).unwrap()).unwrap();
    drop(db);
    assert!(Chain::open(root.path(), spec.clone()).is_err());
    let db = rocksdb::DB::open_default(root.path().join("chain.db")).unwrap();
    db.put(key, original).unwrap();
    drop(db);
    let chain = Chain::open(root.path(), spec.clone()).unwrap();
    let b = fixture::binding(&spec, 2, 1, 2, &fixture::pq(12), None);
    let raw = fixture::raw(
        2,
        0,
        REGISTRY_ADDRESS,
        registration_input(&b).unwrap(),
        2_000_000_000,
    );
    let e = fixture::envelope(&spec, 2, 1, 0, 100, raw.clone(), &fixture::pq(12));
    assert!(chain.validate_pool_auth(&raw, Some(&e)).is_err());
    assert!(chain
        .build_proposal_authenticated(fixture::address(1), 0, 2, None, vec![vec![]; 65], vec![])
        .is_err());
}
