#![allow(clippy::unwrap_used)]
#[path = "../../../tests/common/mod.rs"]
mod common;
#[path = "../../../tests/common/executed.rs"]
mod executed;
use qtsos_protocol::{auth::*, keccak256, safe_rlp as r, Address, B256};
use serde_json::{json, Value};
use sha3::{Digest, Sha3_384};

fn identity() -> ChainIdentity {
    ChainIdentity {
        genesis_hash: B256::with_last_byte(9),
        chain_id: 188868,
    }
}
fn classical() -> k256::ecdsa::SigningKey {
    common::keys(1).remove(0)
}
fn signer() -> Address {
    common::address(&classical())
}
fn seal(payload: &[u8]) -> Vec<u8> {
    digest_seal(keccak256(payload))
}
fn digest_seal(hash: B256) -> Vec<u8> {
    let (sig, id) = classical()
        .sign_prehash_recoverable(hash.as_slice())
        .unwrap();
    let mut s = sig.to_bytes().to_vec();
    s.push(id.to_byte());
    s
}
fn binding(
    key: &Mldsa65Secret,
    epoch: u64,
    height: u64,
    previous: Option<&Mldsa65Secret>,
) -> KeyBinding {
    let b = KeyBinding::request(identity(), signer(), epoch, height, key.public_key());
    let s = digest_seal(b.signing_hash().unwrap());
    b.authorize(s, key, previous).unwrap()
}
fn registry(key: &Mldsa65Secret) -> KeyRegistry {
    let mut r = KeyRegistry::new(identity()).unwrap();
    r.apply(binding(key, 1, 0, None), 0).unwrap();
    r
}
fn context(purpose: Purpose, height: u64, epoch: u64) -> AuthenticationContext {
    AuthenticationContext {
        genesis_hash: identity().genesis_hash,
        chain_id: identity().chain_id,
        protocol_version: 1,
        height,
        round: if purpose == Purpose::Transaction {
            0
        } else {
            3
        },
        purpose: purpose.id(),
        signer: signer(),
        key_epoch: epoch,
    }
}
fn policy() -> HybridPolicy {
    HybridPolicy {
        activation_height: 10,
        suite_id: ML_DSA_65_SUITE,
    }
}

#[test]
fn independent_nist_keygen_and_external_signature_vectors_match_pinned_expectations() {
    let v: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/mldsa65-acvp-reference.json"
    ))
    .unwrap();
    for t in v["keyGeneration"].as_array().unwrap() {
        let seed: [u8; 32] = hex::decode(t["seed"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let secret = Mldsa65Secret::from_seed(&seed);
        assert_eq!(
            hex::encode(Sha3_384::digest(secret.public_key())),
            t["publicKeySha3_384"]
        );
    }
    for t in v["signatureVerification"].as_array().unwrap() {
        let data = |name: &str| hex::decode(t[name].as_str().unwrap()).unwrap();
        let pk = Mldsa65Verifier::from_bytes(&data("pk")).unwrap();
        assert_eq!(
            pk.verify_raw(&data("message"), &data("signature"), &data("context"))
                .is_ok(),
            t["testPassed"].as_bool().unwrap(),
            "tcId {}",
            t["tcId"]
        );
    }
}

#[test]
fn all_consensus_phases_require_two_signatures_and_pin_every_context_field() {
    let key = Mldsa65Secret::from_seed(&[1; 32]);
    let registry = registry(&key);
    let payload = b"unchanged original consensus signing preimage";
    for phase in [
        Purpose::Proposal,
        Purpose::Prepare,
        Purpose::Commit,
        Purpose::RoundChange,
    ] {
        let env = HybridEnvelope::sign(
            context(phase, 100, 1),
            100,
            payload.to_vec(),
            seal(payload),
            &key,
        )
        .unwrap();
        let raw = env.encode().unwrap();
        let decoded = HybridEnvelope::decode(&raw).unwrap();
        assert_eq!(raw, decoded.encode().unwrap());
        assert_eq!(decoded.payload, payload);
        assert_eq!(decoded.classical_signature, seal(payload));
        assert!(decoded
            .verify_at(&registry, policy(), 100, phase, 3)
            .is_ok());
        let mut cases = Vec::new();
        let mut e = env.clone();
        e.pq_signature.clear();
        cases.push(e);
        let mut e = env.clone();
        e.pq_signature[0] ^= 1;
        cases.push(e);
        let mut e = env.clone();
        e.classical_signature.clear();
        cases.push(e);
        let mut e = env.clone();
        e.classical_signature[0] ^= 1;
        cases.push(e);
        let mut e = env.clone();
        e.payload[0] ^= 1;
        cases.push(e);
        let mut e = env.clone();
        e.context.genesis_hash = B256::ZERO;
        cases.push(e);
        let mut e = env.clone();
        e.context.chain_id += 1;
        cases.push(e);
        let mut e = env.clone();
        e.context.signer = Address::ZERO;
        cases.push(e);
        let mut e = env.clone();
        e.context.key_epoch += 1;
        cases.push(e);
        let mut e = env.clone();
        e.context.protocol_version += 1;
        cases.push(e);
        let mut e = env.clone();
        e.suite += 1;
        cases.push(e);
        let mut e = env.clone();
        e.version += 1;
        cases.push(e);
        for e in cases {
            assert!(e.verify_at(&registry, policy(), 100, phase, 3).is_err());
        }
        let mut e = env.clone();
        e.context.round = 4;
        assert!(e.verify_at(&registry, policy(), 100, phase, 4).is_err());
        let mut e = env.clone();
        e.context.height = 99;
        e.valid_until = 99;
        assert!(e.verify_at(&registry, policy(), 99, phase, 3).is_err());
        let different = if phase == Purpose::Commit {
            Purpose::Prepare
        } else {
            Purpose::Commit
        };
        let mut e = env.clone();
        e.context.purpose = different.id();
        assert!(e.verify_at(&registry, policy(), 100, different, 3).is_err());
        assert!(env
            .verify_at(&registry, policy(), 100, different, 3)
            .is_err());
        assert!(env.verify_at(&registry, policy(), 101, phase, 3).is_err());
        assert!(env
            .verify_at(
                &registry,
                HybridPolicy {
                    activation_height: 101,
                    suite_id: 1
                },
                100,
                phase,
                3
            )
            .is_err());
        assert!(env
            .verify_at(
                &registry,
                HybridPolicy {
                    activation_height: 0,
                    suite_id: 999
                },
                100,
                phase,
                3
            )
            .is_err());
    }
}

fn transaction(kind: u8, chain: Option<u64>) -> Vec<u8> {
    let mut fields = if kind == 0 {
        vec![r::number(0), r::number(2_000_000_000), r::number(21000)]
    } else if kind == 1 {
        vec![
            r::number(188868),
            r::number(0),
            r::number(2_000_000_000),
            r::number(21000),
        ]
    } else {
        vec![
            r::number(188868),
            r::number(0),
            r::number(1_000_000_000),
            r::number(3_000_000_000),
            r::number(21000),
        ]
    };
    fields.extend([
        r::bytes(Address::with_last_byte(0x50).as_slice()),
        r::number(1),
        r::bytes(&[]),
    ]);
    if kind != 0 {
        fields.push(r::list(&[]));
    }
    executed::sign_transaction(kind, fields, &classical(), chain)
}
#[test]
fn all_london_transaction_witnesses_preserve_raw_bytes_hash_and_original_authorization() {
    let key = Mldsa65Secret::from_seed(&[1; 32]);
    let registry = registry(&key);
    for kind in 0..=2 {
        let raw = transaction(kind, Some(188868));
        let c = context(Purpose::Transaction, 10, 1);
        let env = HybridEnvelope::sign(c.clone(), 20, raw.clone(), vec![], &key).unwrap();
        for at in [10, 15, 20] {
            let v = env
                .verify_at(&registry, policy(), at, Purpose::Transaction, 0)
                .unwrap();
            assert_eq!(v.transaction_hash, Some(keccak256(&raw)));
            assert_eq!(env.payload, raw);
        }
        assert!(env
            .verify_at(&registry, policy(), 21, Purpose::Transaction, 0)
            .is_err());
        assert!(env
            .verify_at(
                &registry,
                HybridPolicy {
                    activation_height: 0,
                    suite_id: 1
                },
                9,
                Purpose::Transaction,
                0
            )
            .is_err());
        let mut e = env.clone();
        e.valid_until = 21;
        assert!(e
            .verify_at(&registry, policy(), 15, Purpose::Transaction, 0)
            .is_err());
        let mut e = env.clone();
        e.payload = transaction((kind + 1) % 3, Some(188868));
        assert!(e
            .verify_at(&registry, policy(), 15, Purpose::Transaction, 0)
            .is_err());
        assert!(HybridEnvelope::sign(c.clone(), 10011, raw.clone(), vec![], &key).is_err());
        assert!(HybridEnvelope::sign(c.clone(), 9, raw.clone(), vec![], &key).is_err());
        assert!(HybridEnvelope::sign(c, 20, raw, vec![0; 65], &key).is_err());
    }
    assert!(HybridEnvelope::sign(
        context(Purpose::Transaction, 10, 1),
        20,
        transaction(0, None),
        vec![],
        &key
    )
    .is_err());
    assert!(HybridEnvelope::sign(
        context(Purpose::Transaction, 10, 1),
        20,
        transaction(0, Some(1)),
        vec![],
        &key
    )
    .is_err());
    let wrong = Mldsa65Secret::from_seed(&[2; 32]);
    let env = HybridEnvelope::sign(
        context(Purpose::Transaction, 10, 1),
        20,
        transaction(0, Some(188868)),
        vec![],
        &wrong,
    )
    .unwrap();
    assert!(env
        .verify_at(&registry, policy(), 15, Purpose::Transaction, 0)
        .is_err());
}

#[test]
fn registry_enrollment_rotations_and_historical_keys_require_authenticated_monotonic_history() {
    let old = Mldsa65Secret::from_seed(&[1; 32]);
    let new = Mldsa65Secret::from_seed(&[2; 32]);
    let wrong = Mldsa65Secret::from_seed(&[3; 32]);
    let mut registry = registry(&old);
    let before = registry.digest().unwrap();
    let good = binding(&new, 2, 20, Some(&old));
    let mut bads = Vec::new();
    let mut b = good.clone();
    b.previous_proof.clear();
    bads.push(b);
    let mut b = good.clone();
    b.proof[0] ^= 1;
    bads.push(b);
    let mut b = good.clone();
    b.classical_signature[0] ^= 1;
    bads.push(b);
    let mut b = good.clone();
    b.public_key[0] ^= 1;
    bads.push(b);
    let mut b = good.clone();
    b.chain.chain_id += 1;
    bads.push(b);
    bads.push(binding(&new, 2, 20, Some(&wrong)));
    bads.push(binding(&new, 3, 20, Some(&old)));
    bads.push(binding(&new, 2, 0, Some(&old)));
    for bad in bads {
        assert!(registry.apply(bad, 0).is_err());
        assert_eq!(registry.digest().unwrap(), before);
    }
    assert!(registry.apply(good.clone(), 21).is_err());
    assert_eq!(registry.digest().unwrap(), before);
    registry.apply(good.clone(), 10).unwrap();
    assert_eq!(registry.key_at(signer(), 19).unwrap().0, 1);
    assert_eq!(registry.key_at(signer(), 20).unwrap().0, 2);
    assert!(registry.apply(good, 10).is_err());
    assert!(registry
        .apply(binding(&wrong, 3, 30, Some(&new)), 9)
        .is_err());
    let old_env = HybridEnvelope::sign(
        context(Purpose::Transaction, 10, 1),
        25,
        transaction(0, Some(188868)),
        vec![],
        &old,
    )
    .unwrap();
    assert!(old_env
        .verify_at(&registry, policy(), 19, Purpose::Transaction, 0)
        .is_ok());
    assert!(old_env
        .verify_at(&registry, policy(), 20, Purpose::Transaction, 0)
        .is_err());
    let env = HybridEnvelope::sign(
        context(Purpose::Transaction, 20, 2),
        25,
        transaction(0, Some(188868)),
        vec![],
        &new,
    )
    .unwrap();
    assert!(env
        .verify_at(&registry, policy(), 20, Purpose::Transaction, 0)
        .is_ok());
    let bytes = registry.to_json().unwrap();
    let restored = KeyRegistry::from_json(&bytes).unwrap();
    assert_eq!(registry.digest().unwrap(), restored.digest().unwrap());
    let mut json: Value = serde_json::from_slice(&bytes).unwrap();
    let compact = serde_json::to_vec(&json).unwrap();
    assert_eq!(
        KeyRegistry::from_json(&compact).unwrap().digest().unwrap(),
        registry.digest().unwrap()
    );
    json["entries"][1]["binding"]["previous_proof"] = json!("0x");
    assert!(KeyRegistry::from_json(&serde_json::to_vec(&json).unwrap()).is_err());
    let empty = KeyRegistry::new(identity()).unwrap();
    assert!(empty.key_at(signer(), 0).is_err());
}

#[test]
fn valid_alternative_registries_cannot_rebind_an_existing_pq_signature_to_new_chain_or_epoch() {
    let key = Mldsa65Secret::from_seed(&[1; 32]);
    let env = HybridEnvelope::sign(
        context(Purpose::Commit, 100, 1),
        100,
        vec![1, 2, 3],
        seal(&[1, 2, 3]),
        &key,
    )
    .unwrap();
    for identity in [
        ChainIdentity {
            chain_id: 188869,
            ..identity()
        },
        ChainIdentity {
            genesis_hash: B256::with_last_byte(10),
            ..identity()
        },
    ] {
        let b = KeyBinding::request(identity.clone(), signer(), 1, 0, key.public_key());
        let s = digest_seal(b.signing_hash().unwrap());
        let mut registry = KeyRegistry::new(identity.clone()).unwrap();
        registry
            .apply(b.authorize(s, &key, None).unwrap(), 0)
            .unwrap();
        let mut changed = env.clone();
        changed.context.chain_id = identity.chain_id;
        changed.context.genesis_hash = identity.genesis_hash;
        let error = changed
            .verify_at(&registry, policy(), 100, Purpose::Commit, 3)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("ML-DSA-65 signature verification failed"),
            "{error}"
        );
    }
    // Even a caller-authenticated second epoch deliberately reusing the same public key cannot
    // reinterpret an epoch-one witness; the epoch is signed rather than inferred from the key.
    let mut registry = registry(&key);
    registry
        .apply(binding(&key, 2, 90, Some(&key)), 80)
        .unwrap();
    let mut changed = env;
    changed.context.key_epoch = 2;
    assert!(changed
        .verify_at(&registry, policy(), 100, Purpose::Commit, 3)
        .unwrap_err()
        .to_string()
        .contains("ML-DSA-65 signature verification failed"));
}

#[test]
fn bounded_codec_rejects_truncation_trailing_bytes_unknown_versions_and_unbound_keys() {
    let key = Mldsa65Secret::from_seed(&[1; 32]);
    let env = HybridEnvelope::sign(
        context(Purpose::Commit, 100, 1),
        100,
        vec![1, 2, 3],
        seal(&[1, 2, 3]),
        &key,
    )
    .unwrap();
    let bytes = env.encode().unwrap();
    for n in 0..bytes.len() {
        assert!(HybridEnvelope::decode(&bytes[..n]).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(HybridEnvelope::decode(&trailing).is_err());
    let mut unknown = bytes.clone();
    unknown[0] ^= 1;
    assert!(HybridEnvelope::decode(&unknown).is_err());
    let mut unknown = bytes.clone();
    unknown[11] = 255;
    assert!(HybridEnvelope::decode(&unknown).is_err());
    assert!(HybridEnvelope::decode(&vec![0; MAX_ENVELOPE_BYTES + 1]).is_err());
    assert!(HybridEnvelope::sign(
        context(Purpose::Commit, 100, 1),
        100,
        vec![0; MAX_PAYLOAD_BYTES + 1],
        vec![],
        &key
    )
    .is_err());
    let mut value = serde_json::to_value(&env).unwrap();
    value["public_key"] = json!("0x00");
    assert!(serde_json::from_value::<HybridEnvelope>(value).is_err());
    assert!(Mldsa65Verifier::from_bytes(&vec![0; ML_DSA_65_PUBLIC_BYTES - 1]).is_err());
    assert!(Mldsa65Verifier::from_bytes(&key.public_key())
        .unwrap()
        .verify_raw(&[], &vec![0; ML_DSA_65_SIGNATURE_BYTES], &vec![0; 256])
        .is_err());
    assert!(KeyRegistry::from_json(&vec![0; MAX_REGISTRY_BYTES + 1]).is_err());
    let mut snapshot: Value = serde_json::from_slice(&registry(&key).to_json().unwrap()).unwrap();
    snapshot["unexpected"] = json!(true);
    assert!(KeyRegistry::from_json(&serde_json::to_vec(&snapshot).unwrap()).is_err());
    snapshot.as_object_mut().unwrap().remove("unexpected");
    snapshot["entries"] = json!(vec![snapshot["entries"][0].clone(); 257]);
    assert!(
        KeyRegistry::from_json(&serde_json::to_vec(&snapshot).unwrap())
            .err()
            .unwrap()
            .to_string()
            .contains("entry budget")
    );
}
