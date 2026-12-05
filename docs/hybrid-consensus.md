# QTS Hybrid Consensus v1

This opt-in laboratory profile adds **classical plus ML-DSA-65 authentication** to ShieldBFT Proposal, Prepare, Commit and RoundChange messages, their embedded certificates, and finalized block commit certificates. All validators in this profile use the independent Unix-socket signer. PQ seeds and classical validator keys stay in that process; the node receives signed messages and transport ECDH results.

The profile has a distinct, version-2 genesis configuration and remains loopback-only. It does not activate an existing chain. Legacy chains and the transaction-only hybrid profile retain their original genesis encodings, consensus signatures and database schemas. Whole-system `post_quantum_implemented` remains false: contract-level signatures, wallet migration, public activation, transport confidentiality and production assurance remain separate work.

## Configuration and activation

`config.qtsHybrid.version` is `2`, with `suite: 1`, `activationHeight` for transactions, `consensusActivationHeight` for consensus, and sorted `genesisKeys`. Both activation heights must be nonzero. All initial validators must have bootstrap PQ keys. The sixth genesis extra-data item contains the previous `QTSHG001` profile encoding with `consensusActivationHeight` appended; the seventh item is an empty consensus-certificate list. These bytes are part of the genesis identity.

```sh
qtsos auth local-genesis --genesis LOCAL_BASE_GENESIS \
  --genesis-keys SORTED_PUBLIC_KEYS_JSON --activation-height 1 \
  --consensus-activation-height 1 --out NEW_LOCAL_CONSENSUS_GENESIS
```

Before consensus activation, classical messages/certificates may be accepted under the explicitly configured policy. Supplied hybrid proofs are always verified. From activation, missing PQ proofs fail; removing an extension or using an old client does not downgrade the chain. The independent signer requires a PQ key and emits hybrid messages throughout this profile, including before mandatory activation. Local validator-keystore mode is refused, with no fallback when the signer or PQ key is unavailable.

Validator additions also require a registered PQ key effective for the next height. Proposal verification checks the prospective validator set before signing; final import repeats the check. A transaction's registration cannot authorize another transaction in the same block. The transaction rules and first-enrollment trust assumptions remain those in the [transaction profile](hybrid-chain.md).

## Message and finality authentication

The signed message item becomes:

```text
RLP[originalPayload, originalClassicalSignature,
    bytes(QTSHA001 messageWitness), bytes(QTSHA001 commitSealWitness or empty)]
```

The original classical signing preimage is `RLP[messageCode, originalPayload]`. Its existing recoverable signature is retained. The message witness signs that exact preimage, original signature and the chain/genesis, height, round, purpose and key epoch defined by [Hybrid Authentication v1](hybrid-authentication.md). Proposal, Prepare, Commit and RoundChange have different purpose IDs. Every embedded Prepare and RoundChange is independently authenticated against the chain registry, in addition to the existing quorum, distinct-author and prepared-value checks. A valid outer signature cannot excuse a stripped or invalid embedded proof.

Commit also produces a separate **CommitSeal** witness, purpose ID `6`. It signs the header's commit preimage and the original classical commit seal. It is distinct from the Commit message witness: one authenticates a network message, the other provides a self-contained finality certificate for block synchronization. Reusing one as the other fails purpose/payload checks.

The seventh block extra-data item is:

```text
RLP[[keyEpoch, pqSignature], ...]
```

Entries correspond one-for-one, in order, to the classical commit seals in the fifth item. Signers are recovered from the original classical seals and must be distinct active validators. Every required classical commit has a matching PQ proof under the key effective at that inclusion height. Quorum remains the existing ShieldBFT quorum; this adds authentication, not a different voting threshold.

As with existing classical seals, the appended PQ certificate is excluded from the commit preimage and canonical block hash, avoiding self-reference and preserving a stable identifier across different valid quorum subsets. The transaction authentication extension, registry roots and all ordinary header fields remain inside that preimage. Receivers must validate the certificate; matching the canonical block hash alone is insufficient. Uncommitted proposals require an empty certificate.

## Signing authority and durable protection

Initialize and run a new authority with both encrypted keystores:

```sh
qtsos signer init --genesis NEW_LOCAL_CONSENSUS_GENESIS \
  --signer-dir PRIVATE_SIGNER_DIR --anchor-dir SEPARATE_PRIVATE_ANCHOR_DIR \
  --keystore CLASSICAL_V3_KEYSTORE --password-file CLASSICAL_PASSWORD \
  --pq-keystore PQ_KEYSTORE --pq-password-file PQ_PASSWORD \
  --admin-token-out NEW_ADMIN_TOKEN

qtsos signer serve --genesis NEW_LOCAL_CONSENSUS_GENESIS \
  --signer-dir PRIVATE_SIGNER_DIR --anchor-dir SEPARATE_PRIVATE_ANCHOR_DIR \
  --keystore CLASSICAL_V3_KEYSTORE --password-file CLASSICAL_PASSWORD \
  --pq-keystore PQ_KEYSTORE --pq-password-file PQ_PASSWORD
```

Use the existing explicit `signer handover` and node `--validator-signer-socket` / `--validator-signer-credentials` flow. Nodes do not receive either keystore/password. The signer exposes only typed consensus signing; it does not expose arbitrary hash/PQ signing or transaction signing. Its RLPx static public key remains the validator's classical transport identity; transport encryption has not been replaced with a PQ key exchange.

The authority validates height, round, membership, proposal/certificates and prepared locks. It creates the classical signature and PQ witnesses, then synchronously commits the **complete message bytes** to the separate anchor followed by the primary database. Only after both writes succeed are bytes returned. The existing slot is still height/round/message-type: a different payload in the same slot fails across instances. Retries return the exact persisted bytes, including randomized PQ signatures. Handover preserves records and prepared locks, increments the fencing epoch and refuses old sessions, including retries. Persistence uncertainty stops signing.

Hybrid authorities use `QTSOS_SIGNER_V2` and `QTSOS_SIGNER_BACKUP_V2`. Legacy authority/backup formats remain unchanged. A hybrid authority's checkpoint includes authenticated registry history and the committed head in the same guarded revision as signatures and fencing state. Primary repair, missing-primary reconstruction and exact-current backup restore continue to use the independently retained anchor. A stale or tampered backup, older anchor against a newer primary, missing anchor, or different chain/profile is refused.

Backups contain public key history and protection state, **not either private key, password or plaintext credential**. Keep encrypted key backups and passwords separately. Restoring protection state cannot recreate a lost PQ seed. Fencing applies to clients sharing the authority; using both private keys elsewhere does not follow its journal. Copying and independently rolling back both complete authority and anchor remains outside software-only rollback detection; distributed HA, hardware monotonic counters and a production security review are not implemented.

## Registry advancement and key rotation

The signer advances a hybrid checkpoint only from bounded batches of **full finalized blocks**, not header-only requests or caller-supplied registry files. It validates transaction roots, header/certificate rules, transaction witnesses, registration transitions and committed registry digests. It retains the resulting registry atomically with its new head and reset signing window. Full EVM execution and state-root validation remain the node's responsibility; the signer does not execute the EVM.

At each signature it selects the key epoch from that authenticated registry at the exact signing height. A finalized rotation can invalidate the loaded key at its future effective height. The authority then refuses signing; it never continues with a classical signature alone. Stop the validator and signer, install the matching separately backed-up PQ keystore, restart against the same retained anchor, and explicitly grant a new node fencing epoch when restarting the node. The test suite exercises rotation, old-key refusal, backup restore and resumption with the new key. No classical-only reset is available.

## Storage, transport and resource limits

Consensus-profile chains use schema **6** with a single retained state and **7** with a history window. Transaction-only hybrid schemas 4/5 and legacy schemas 2/3 remain separate. A restored chain verifier loads the authenticated registry checkpoint, so it does not fall back to bootstrap keys after rotation. Auditing rechecks registry transitions and hybrid finality from genesis.

Native block sync carries the seventh header item. Active consensus sessions carry the extended signed items on the existing message codes; chain identity prevents cross-profile peers from being accepted as the same chain. Ordinary legacy and transaction-only hybrid consensus messages retain their original two-field encoding.

The existing transaction-profile limits still apply. Additionally, the consensus profile caps aggregate original transaction bytes at **384 KiB per block**, enforced at pool admission for an individual transaction, proposal selection and full import. A standalone hybrid envelope has a 1 MiB preimage limit. Certificates contain at most 128 entries, matching the active-engine validator bound; other networking, retained-message and IPC budgets also apply. Each Commit produces two PQ signatures, and Proposal witnesses repeat their signing preimage. These limits bound the local experiment; no throughput or sustained capacity target has been established. Pending transaction-witness gossip is still absent: submit directly to a validator.

## Local validation

```sh
cargo test -p qtsos-node -p qtsos-chain --all-features --release --locked \
  --lib --test signer --test hybrid_consensus
cargo build -p qtsos-node --no-default-features --release --locked \
  --bin qtsos --example shieldbft-fixture --example interop-fixture
python3 tools/verify/hybrid_consensus_local.py --previous PREVIOUS_QTSOS_BINARY
```

Tests cover all message purposes, embedded proof stripping, separate commit-seal domains, wrong chains/epochs, valid classical quorums with invalid PQ finality, activation, rotation, restart and state-window conversion. Authority tests preserve copied-instance fencing, conflicting-payload refusal, exact retry bytes, crash-restored prepared locks, stale/corrupt backups and independent-anchor rollback refusal. The executable harness runs five local validators with five independent signers and a native reader, exercises operation with one validator offline, compares canonical block fields and complete receipts across all six databases (valid commit-certificate subsets may differ), separately audits the certificates, and resumes after anchored primary recovery.

These are QTSOS local hybrid-profile tests. They are not a new five-reference-client replacement run, existing-chain migration, independent cryptographic review, public-network benchmark or production acceptance. Previous validation reports keep their original binary and scope. Existing contract permits/`ecrecover`, wallet integration, pending-witness gossip and live-chain activation remain unfinished.
