#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
#[path = "../../../tests/common/hybrid_chain.rs"]
mod fixture;
use qtsos_chain::{replace_round, with_consensus_seals, Chain};
use qtsos_protocol::{auth::*, shieldbft::ExtraData};
#[test]
fn full_classical_quorum_cannot_strip_corrupt_or_replay_the_hybrid_commit_certificate() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::consensus_spec(4, 1);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    assert_eq!(chain.info().unwrap().schema_version, 6);
    let block = chain
        .build_proposal(fixture::address(1), 0, 1, None, vec![])
        .unwrap();
    let valid = fixture::consensus_finalize(&spec, chain.hybrid_registry().unwrap(), &block, 3);
    let before = chain.info().unwrap().head;
    let raw = replace_round(
        &valid,
        0,
        ExtraData::decode(&valid.header.extra_data).unwrap().seals,
    )
    .unwrap();
    assert!(chain.import(&raw).is_err());
    let mut bad = ExtraData::decode(&valid.header.extra_data)
        .unwrap()
        .consensus_seals
        .unwrap();
    bad[0].signature[0] ^= 1;
    assert!(chain
        .import(&with_consensus_seals(&valid, bad).unwrap())
        .is_err());
    assert_eq!(chain.info().unwrap().head.hash, before.hash);
    let mut epoch = ExtraData::decode(&valid.header.extra_data)
        .unwrap()
        .consensus_seals
        .unwrap();
    epoch[0].epoch += 1;
    assert!(chain
        .import(&with_consensus_seals(&valid, epoch).unwrap())
        .is_err());
    let mut swapped = ExtraData::decode(&valid.header.extra_data)
        .unwrap()
        .consensus_seals
        .unwrap();
    swapped.swap(0, 1);
    assert!(chain
        .import(&with_consensus_seals(&valid, swapped).unwrap())
        .is_err());
    chain.import(&valid).unwrap();
    let block = chain
        .build_proposal(fixture::address(1), 0, 2, None, vec![])
        .unwrap();
    let second = fixture::consensus_finalize(&spec, chain.hybrid_registry().unwrap(), &block, 3);
    assert!(chain
        .import(
            &with_consensus_seals(
                &second,
                ExtraData::decode(&valid.header.extra_data)
                    .unwrap()
                    .consensus_seals
                    .unwrap()
            )
            .unwrap()
        )
        .is_err());
    chain.import(&second).unwrap();
    chain.configure_state_history(3).unwrap();
    assert_eq!(chain.info().unwrap().schema_version, 7);
    chain.audit().unwrap();
    drop(chain);
    let mut chain = Chain::open(root.path(), spec).unwrap();
    chain.audit().unwrap();
    chain.configure_state_history(1).unwrap();
    assert_eq!(chain.info().unwrap().schema_version, 6);
}
#[test]
fn consensus_activation_is_genesis_bound_and_rotated_keys_are_selected_at_the_inclusion_height() {
    let root = tempfile::tempdir().unwrap();
    let spec = fixture::consensus_spec(1, 2);
    let mut chain = Chain::open(root.path(), spec.clone()).unwrap();
    let block = chain
        .build_proposal(fixture::address(1), 0, 1, None, vec![])
        .unwrap();
    let signed = common::sign(&block.header, &common::keys(1));
    // Before consensus activation, the classic certificate may be used only with an explicit empty seventh field.
    chain
        .import(
            &replace_round(
                &block,
                0,
                ExtraData::decode(&signed.extra_data).unwrap().seals,
            )
            .unwrap(),
        )
        .unwrap();
    let cert = fixture::binding(&spec, 1, 2, 3, &fixture::pq(25), Some(&fixture::pq(11)));
    let tx = fixture::raw(
        1,
        0,
        REGISTRY_ADDRESS,
        registration_input(&cert).unwrap(),
        2_000_000_000,
    );
    let env = fixture::envelope(&spec, 1, 1, 0, 100, tx.clone(), &fixture::pq(11));
    let block = chain
        .build_proposal_authenticated(fixture::address(1), 0, 2, None, vec![tx], vec![env])
        .unwrap();
    chain
        .import(&fixture::consensus_finalize(
            &spec,
            chain.hybrid_registry().unwrap(),
            &block,
            1,
        ))
        .unwrap();
    let block = chain
        .build_proposal(fixture::address(1), 0, 3, None, vec![])
        .unwrap();
    let (sig, id) = fixture::classical(1)
        .sign_prehash_recoverable(block.header.commit_digest().unwrap().as_slice())
        .unwrap();
    let mut seal = sig.to_bytes().to_vec();
    seal.push(id.to_byte());
    assert!(sign_consensus(
        chain.hybrid_registry().unwrap(),
        fixture::address(1),
        3,
        0,
        Purpose::CommitSeal,
        block.header.commit_preimage().unwrap(),
        seal.clone(),
        &fixture::pq(11)
    )
    .is_err());
    let proof = sign_consensus(
        chain.hybrid_registry().unwrap(),
        fixture::address(1),
        3,
        0,
        Purpose::CommitSeal,
        block.header.commit_preimage().unwrap(),
        seal.clone(),
        &fixture::pq(25),
    )
    .unwrap();
    let final_block = with_consensus_seals(
        &replace_round(&block, 0, vec![seal]).unwrap(),
        vec![ConsensusSeal {
            epoch: proof.context.key_epoch,
            signature: proof.pq_signature,
        }],
    )
    .unwrap();
    chain.import(&final_block).unwrap();
    chain.audit().unwrap();
    drop(chain);
    // Restored registry must advance the protocol verifier too, not silently reuse bootstrap keys.
    let mut chain = Chain::open(root.path(), spec).unwrap();
    let block = chain
        .build_proposal(fixture::address(1), 0, 4, None, vec![])
        .unwrap();
    let seal = classical_seal(&block);
    let proof = sign_consensus(
        chain.hybrid_registry().unwrap(),
        fixture::address(1),
        4,
        0,
        Purpose::CommitSeal,
        block.header.commit_preimage().unwrap(),
        seal.clone(),
        &fixture::pq(25),
    )
    .unwrap();
    chain
        .import(
            &with_consensus_seals(
                &replace_round(&block, 0, vec![seal]).unwrap(),
                vec![ConsensusSeal {
                    epoch: 2,
                    signature: proof.pq_signature,
                }],
            )
            .unwrap(),
        )
        .unwrap();
    chain.audit().unwrap();
}
fn classical_seal(block: &qtsos_protocol::Block) -> Vec<u8> {
    let (s, id) = fixture::classical(1)
        .sign_prehash_recoverable(block.header.commit_digest().unwrap().as_slice())
        .unwrap();
    let mut out = s.to_bytes().to_vec();
    out.push(id.to_byte());
    out
}
