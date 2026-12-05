#![allow(clippy::unwrap_used)]
use super::*;
use crate::consensus::support as common;
use crate::pool::PoolConfig;
use qtsos_protocol::{safe_rlp as r, ChainSpec, U256};
fn spec(keys: &[k256::ecdsa::SigningKey]) -> ChainSpec {
    let mut genesis: Value =
        serde_json::from_slice(&common::genesis_json(keys, json!({}), 30000)).unwrap();
    genesis["config"]["chainId"] = json!(188868);
    genesis["config"]["qbft"]["requesttimeoutseconds"] = json!(1);
    ChainSpec::from_json(&serde_json::to_vec(&genesis).unwrap()).unwrap()
}
fn collect(actions: Vec<Action>, code: u8) -> Vec<Vec<u8>> {
    actions
        .into_iter()
        .filter_map(|a| match a {
            Action::Send { code: c, raw } if c == code => Some(raw),
            _ => None,
        })
        .collect()
}
#[test]
fn prepared_value_survives_round_change_and_future_prepares_are_not_lost() {
    let keys = common::keys(4);
    let spec = spec(&keys);
    let roots = (0..4)
        .map(|_| tempfile::tempdir().unwrap())
        .collect::<Vec<_>>();
    let mut chains = roots
        .iter()
        .map(|root| Chain::open(root.path().join("chain"), spec.clone()).unwrap())
        .collect::<Vec<_>>();
    let mut engines = roots
        .iter()
        .zip(&chains)
        .zip(&keys)
        .map(|((root, chain), key)| {
            Engine::open(
                &root.path().join("journal"),
                chain,
                SecretKey::from_slice(&key.to_bytes()).unwrap(),
                true,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let pool = TransactionPool::new(PoolConfig::default()).unwrap();
    let now = 100;
    let actions = engines[0].tick(&chains[0], &pool, now).unwrap();
    let proposal = actions
        .iter()
        .find_map(|a| {
            if let Action::Send {
                code: PROPOSAL,
                raw,
            } = a
            {
                Some(raw.clone())
            } else {
                None
            }
        })
        .unwrap();
    let original = codec::decode(PROPOSAL, &proposal, &chains[0].pending_validators())
        .unwrap()
        .block
        .unwrap();
    let mut prepares = collect(actions, PREPARE);
    for i in 1..4 {
        prepares.extend(collect(
            engines[i]
                .receive(&chains[i], PROPOSAL, &proposal, now)
                .unwrap(),
            PREPARE,
        ));
    }
    for prepare in &prepares {
        for i in 0..4 {
            let _ = engines[i]
                .receive(&chains[i], PREPARE, prepare, now)
                .unwrap();
        }
    }
    assert!(engines.iter().all(|e| e
        .journal
        .state
        .prepared
        .as_ref()
        .is_some_and(|p| p.round == 0)));
    // Simulate a timeout after prepare quorum, with all remote commit messages withheld.
    let mut changes = Vec::new();
    for i in 0..4 {
        engines[i].round_started = Instant::now() - Duration::from_secs(5);
        changes.extend(collect(
            engines[i].tick(&chains[i], &pool, now).unwrap(),
            ROUND_CHANGE,
        ));
    }
    for change in &changes {
        for i in 0..4 {
            engines[i]
                .receive(&chains[i], ROUND_CHANGE, change, now)
                .unwrap();
        }
    }
    let actions = engines[1].tick(&chains[1], &pool, now).unwrap();
    let reproposal = actions
        .iter()
        .find_map(|a| {
            if let Action::Send {
                code: PROPOSAL,
                raw,
            } = a
            {
                Some(raw.clone())
            } else {
                None
            }
        })
        .unwrap();
    let message = codec::decode(PROPOSAL, &reproposal, &chains[0].pending_validators()).unwrap();
    let next = message.block.unwrap();
    assert_eq!(next.header.beneficiary, original.header.beneficiary);
    assert_eq!(next.header.hash().unwrap(), original.header.hash().unwrap());
    assert_ne!(
        next.header.commit_digest().unwrap(),
        original.header.commit_digest().unwrap()
    );
    let mut prepares = collect(actions, PREPARE);
    // A prepared message may arrive before the proposal which justifies entering its round.
    for prepare in &prepares {
        engines[2]
            .receive(&chains[2], PREPARE, prepare, now)
            .unwrap();
    }
    for i in [0, 2, 3] {
        prepares.extend(collect(
            engines[i]
                .receive(&chains[i], PROPOSAL, &reproposal, now)
                .unwrap(),
            PREPARE,
        ));
    }
    assert!(engines[2].rounds[&1]
        .prepares
        .contains_key(&common::address(&keys[1])));
    let mut commits = Vec::new();
    for prepare in &prepares {
        for i in 0..4 {
            commits.extend(collect(
                engines[i]
                    .receive(&chains[i], PREPARE, prepare, now)
                    .unwrap(),
                COMMIT,
            ));
        }
    }
    let mut finalized = [false; 4];
    for commit in commits {
        for i in 0..4 {
            for action in engines[i]
                .receive(&chains[i], COMMIT, &commit, now)
                .unwrap()
            {
                if let Action::Finalize(block) = action {
                    chains[i].import(&block).unwrap();
                    finalized[i] = true;
                }
            }
        }
    }
    assert!(finalized.iter().all(|f| *f));
    for chain in &chains {
        assert_eq!(
            chain.head().hash().unwrap(),
            original.header.hash().unwrap()
        );
        assert_eq!(
            ExtraData::decode(&chain.head().extra_data).unwrap().round,
            1
        );
    }
}
#[test]
fn durable_signer_rejects_equivocation_wrong_identity_and_database_rollback() {
    let keys = common::keys(1);
    let spec = spec(&keys);
    let root = tempfile::tempdir().unwrap();
    let mut chain = Chain::open(root.path().join("chain"), spec.clone()).unwrap();
    let path = root.path().join("journal");
    let key = SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    let who = wallet::address(&key);
    let payload = codec::prepare_payload(1, 0, B256::repeat_byte(1));
    let mut journal = Journal::open(&path, &chain, who).unwrap();
    let first = journal
        .sign(Some(&key), PREPARE, 0, &payload, |s| s.to_vec())
        .unwrap();
    drop(journal);
    let mut journal = Journal::open(&path, &chain, who).unwrap();
    assert_eq!(
        journal
            .sign(Some(&key), PREPARE, 0, &payload, |s| s.to_vec())
            .unwrap(),
        first
    );
    assert!(journal
        .sign(
            Some(&key),
            PREPARE,
            0,
            &codec::prepare_payload(1, 0, B256::repeat_byte(2)),
            |s| s.to_vec()
        )
        .unwrap_err()
        .to_string()
        .contains("double-sign"));
    drop(journal);
    assert!(Journal::open(&path, &chain, Address::ZERO)
        .unwrap_err_string()
        .contains("identity"));
    let mut journal = Journal::open(&path, &chain, who).unwrap();
    let block = chain.build_proposal(who, 0, 100, None, Vec::new()).unwrap();
    let seal = wallet::sign_digest(&key, block.header.commit_digest().unwrap());
    chain
        .import(&replace_round(&block, 0, vec![seal]).unwrap())
        .unwrap();
    journal.sync_chain(&chain).unwrap();
    drop(journal);
    let rollback = Chain::open(root.path().join("rollback"), spec).unwrap();
    assert!(Journal::open(&path, &rollback, who)
        .unwrap_err_string()
        .contains("rollback"));
}
trait ErrorString {
    fn unwrap_err_string(self) -> String;
}
impl<T> ErrorString for Result<T> {
    fn unwrap_err_string(self) -> String {
        match self {
            Ok(_) => panic!("expected failure"),
            Err(e) => e.to_string(),
        }
    }
}
#[test]
fn codec_rejects_cross_type_high_s_and_duplicate_proof_authors() {
    let keys = common::keys(4);
    let validators = keys.iter().map(common::address).collect::<Vec<_>>();
    let key = SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    let payload = codec::prepare_payload(1, 0, B256::repeat_byte(1));
    let raw = codec::encode_signed(PREPARE, &payload, &key);
    assert!(codec::decode(COMMIT, &raw, &validators).is_err());
    let item = r::decode(&raw).unwrap();
    let f = item.list().unwrap();
    let mut signature = f[1].bytes().unwrap().to_vec();
    let order = U256::from_str_radix(
        "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141",
        16,
    )
    .unwrap();
    let high = order - U256::from_be_slice(&signature[32..64]);
    signature[32..64].copy_from_slice(&high.to_be_bytes::<32>());
    signature[64] ^= 1;
    assert!(codec::decode(
        PREPARE,
        &r::list(&[payload, r::bytes(&signature)]),
        &validators
    )
    .is_err());
    let message = codec::decode(PREPARE, &raw, &validators).unwrap();
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path(), spec(&keys)).unwrap();
    let block = chain
        .build_proposal(validators[0], 0, 100, None, Vec::new())
        .unwrap();
    let proposal_payload = codec::proposal_payload(1, 0, &block);
    let signed = codec::encode_signed(PROPOSAL, &proposal_payload, &key);
    let proposal = codec::proposal(&signed, &[], &[message.signed.clone(), message.signed]);
    assert!(codec::decode(PROPOSAL, &proposal, &validators).is_err());
}

#[test]
fn invalid_proposals_are_rejected_before_any_local_signature() {
    let keys = common::keys(4);
    let root = tempfile::tempdir().unwrap();
    let chain = Chain::open(root.path().join("chain"), spec(&keys)).unwrap();
    let key = SecretKey::from_slice(&keys[0].to_bytes()).unwrap();
    let mut engine = Engine::open(&root.path().join("journal"), &chain, key, true).unwrap();
    let block = chain
        .build_proposal(wallet::address(&key), 0, 100, None, Vec::new())
        .unwrap();
    for (field, value) in [
        (14, r::bytes(&[1; 8])),
        (15, r::number(1)),
        (3, r::bytes(B256::ZERO.as_slice())),
    ] {
        let mut fields = block.header.fields.clone();
        fields[field] = value;
        let bad = Block::decode(&r::list(&[r::list(&fields), r::list(&[]), r::list(&[])])).unwrap();
        let payload = codec::proposal_payload(1, 0, &bad);
        let signed = codec::encode_signed(PROPOSAL, &payload, &key);
        assert!(engine
            .receive(&chain, PROPOSAL, &codec::proposal(&signed, &[], &[]), 100)
            .is_err());
        assert!(engine.journal.state.records.is_empty());
        assert_eq!(chain.head().number, 0);
    }
    let payload = codec::proposal_payload(1, 0, &block);
    let signed = codec::encode_signed(PROPOSAL, &payload, &key);
    let actions = engine
        .receive(&chain, PROPOSAL, &codec::proposal(&signed, &[], &[]), 100)
        .unwrap();
    assert!(!collect(actions, PREPARE).is_empty());
}

#[test]
fn hybrid_activation_accepts_legacy_votes_only_before_the_committed_height() {
    let (root, mut chain, key, _pq) = codec::hybrid_protocol_tests::fixture(2);
    let journal = Journal::open(
        &root.path().join("observer"),
        &chain,
        Address::with_last_byte(0xee),
    )
    .unwrap();
    let mut engine = Engine::from_journal(&chain, journal, None, false).unwrap();
    let block = chain
        .build_proposal(wallet::address(&key), 0, 3, None, vec![])
        .unwrap();
    let hash = block.header.commit_digest().unwrap();
    let proposal = codec::proposal(
        &codec::encode_signed(PROPOSAL, &codec::proposal_payload(1, 0, &block), &key),
        &[],
        &[],
    );
    engine.receive(&chain, PROPOSAL, &proposal, 3).unwrap();
    engine
        .receive(
            &chain,
            PREPARE,
            &codec::encode_signed(PREPARE, &codec::prepare_payload(1, 0, hash), &key),
            3,
        )
        .unwrap();
    let actions = engine
        .receive(
            &chain,
            COMMIT,
            &codec::encode_signed(COMMIT, &codec::commit_payload(1, 0, hash, &key), &key),
            3,
        )
        .unwrap();
    let finalized = actions
        .into_iter()
        .find_map(|a| match a {
            Action::Finalize(b) => Some(b),
            _ => None,
        })
        .unwrap();
    chain.import(&finalized).unwrap();
    engine.synchronize(&chain).unwrap();
    let block = chain
        .build_proposal(wallet::address(&key), 0, 6, None, vec![])
        .unwrap();
    let proposal = codec::proposal(
        &codec::encode_signed(PROPOSAL, &codec::proposal_payload(2, 0, &block), &key),
        &[],
        &[],
    );
    assert!(engine.receive(&chain, PROPOSAL, &proposal, 6).is_err());
}
