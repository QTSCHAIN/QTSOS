# QTS Hybrid Transactions v1

This experimental, opt-in local chain profile requires **both the original Ethereum transaction signature and an ML-DSA-65 witness** from its configured activation height. Keys and witnesses are committed by block headers, validated during block import and stored atomically with execution results. Original signed transaction bytes and transaction hashes remain unchanged.

This profile has a distinct genesis identity. It is not an in-place upgrade of an existing chain. The default compatible profile retains its original admission rules, header encoding and database formats. Runtime checks restrict hybrid-profile HTTP/P2P listeners and configured peer addresses to literal loopback addresses.

This version-1 transaction-only profile still uses classical consensus signatures. The separate version-2 [hybrid consensus profile](hybrid-consensus.md) adds independent hybrid signing and finality certificates; it has a different genesis and database versions. Contract-level `ecrecover`, permits and other signature authorizations remain classical. `post_quantum_implemented` therefore remains false for whole-system protection. This development profile has no independent production security review or public performance claim.

## Genesis identity and trust

`config.qtsHybrid` contains `version: 1`, `suite: 1`, a nonzero `activationHeight`, and `genesisKeys`. Each genesis key has a classical `signer` address and a 1,952-byte ML-DSA-65 `publicKey`. There must be 1..16 entries, strictly ordered by address without duplicates.

The sixth item in ShieldBFT genesis extra data is a byte string containing:

```text
RLP["QTSHG001", version, suite, activationHeight, [[signer, publicKey], ...]]
```

The parser requires the configured profile to match these bytes exactly. Thus changing the policy or bootstrap keys changes the genesis hash. Bootstrap keys are trusted as part of genesis, rather than using a certificate that refers circularly to a not-yet-computed genesis hash. The registry is constructed with the final chain ID and genesis hash after this commitment is established.

`qtsos auth local-genesis` creates the extension from an existing local base genesis and a JSON array of public keys. It refuses to overwrite its output. Use public test wallets and a separate database; never reuse live validator keys for this procedure.

```sh
qtsos auth local-genesis --genesis LOCAL_BASE_GENESIS \
  --genesis-keys SORTED_PUBLIC_KEYS_JSON --activation-height 1 --out NEW_LOCAL_GENESIS
qtsos init --genesis NEW_LOCAL_GENESIS --chain-dir NEW_LOCAL_CHAIN
qtsos auth export-registry --genesis NEW_LOCAL_GENESIS \
  --chain-dir STOPPED_LOCAL_CHAIN --out REGISTRY_SNAPSHOT
```

## Block commitments and verification

The first five items of extra data retain their existing meanings. Every non-genesis hybrid block has a sixth byte-string item containing:

```text
RLP["QTSHB001", parentRegistryRoot, postRegistryRoot,
    [[transactionIndex, fromHeight, validUntil, keyEpoch, pqSignature], ...]]
```

Registry roots are canonical SHA3-384 digests, each 48 bytes. Witness indices are strictly increasing and unique. Genesis identity, chain ID and signer are reconstructed from the trusted profile and the original signed transaction; the compact signature authenticates the complete context and raw transaction defined in [Hybrid Authentication v1](hybrid-authentication.md).

Import verifies the parent registry root, every supplied witness, mandatory witness presence, registration certificates and the resulting registry root. It also verifies the existing consensus certificate and executes the full London block, checking gas, receipts, bloom and state/transaction/receipt roots. A valid classical quorum certificate does not excuse missing or invalid transaction authentication.

All witnesses in a block use the **parent registry**. Registration changes become effective strictly after their containing block, so one transaction cannot change the key used to authorize another transaction in that same block. The digest commits pending future rotations as well as effective keys. Unknown epochs, expired witnesses, substituted transaction bytes and mismatched roots fail before database mutation.

Even before activation, a supplied witness must verify. From activation onward every ordinary transaction needs a witness. Registry transactions always need one. All transactions in this profile require a protected chain ID.

## Paid enrollment and rotation

The reserved registry address is `0x0000000000000000000000000000000000007a01`. It cannot contain EVM code. A registration is a normal signed Ethereum transaction to this address, with zero value and calldata `QTSKEY01` followed by the exact compact canonical JSON encoding of a key-binding certificate. `auth registration-data --binding CERTIFICATE` produces these transaction fields.

Registration consumes the owner's normal nonce, pays London gas and executes the code-free account call. Its certificate requires the owner's classical signature and proof of possession by the new PQ key. Rotation also requires approval by the previous PQ key. The certificate's effective height must be greater than the actual inclusion height; a delayed transaction can become inadmissible and need a new certificate.

**The complete registration transaction also requires a PQ witness**, including for first enrollment. A certificate alone does not bind its enclosing nonce or fee fields. For an unknown account, the valid owner-authorized enrollment certificate selects the new key solely to verify that exact transaction. For an existing account, the currently effective key must authorize the complete transaction, including a rotation transaction. Consequently changing the fee, gas or nonce requires a new witness; ordinary replacement rules still apply.

First enrollment assumes the classical owner is still trusted. An attacker who already controls that classical key can create a competing initial enrollment. Trusted genesis bindings avoid this first-enrollment window for bootstrap accounts. There is no classical-only PQ reset or lost-key recovery bypass.

## Persistence and query semantics

Hybrid chains use database schema **4** with a single retained state and **5** with a larger configured history window. Legacy schemas 2/3 remain separate. Registry checkpoints are in the same synchronized RocksDB batch as block, state, receipts, validators and head metadata. Startup authenticates the checkpoint, genesis trust anchors and the head's registry commitment. `audit` replays registration and witness transitions from genesis. History-window conversion preserves the registry checkpoint; retaining a window does not recreate pruned states.

`auth export-registry` opens a stopped database and exports a version-2 registry snapshot, its trusted digest and source head. Version 2 commits genesis keys plus the authenticated binding history. Version-1 standalone snapshots and their digests retain their previous encoding. Offline commands still require `--registry-hash`; a snapshot is a signing input, not a substitute for normal chain validation or protection against replacing both a checkpoint and its trust anchor.

The durable transaction pool stores each witness alongside its original raw transaction in an atomic journal batch. Its byte accounting includes the witness. Crash recovery revalidates witnesses at the next inclusion height. Refreshing a witness for the same transaction hash preserves the original admission time and TTL. A committed rotation, expiry or key-epoch mismatch removes stale pool entries on revalidation. Orphan or malformed witness journal rows are refused.

Both HTTP and WebSocket support these conditional methods:

| Method | Parameters and result |
| --- | --- |
| `qtsos_sendHybridTransaction` | One hex-encoded `QTSHA001` envelope; returns the unchanged Ethereum transaction hash after authentication, normal pool checks and durable admission |
| `qtsos_getHybridState` | No parameters, or one signer address; returns the current committed registry root, head, activation policy and optionally the signer's key at the next height |

The state query has no historical selector or Merkle account proof. An unknown or not-yet-effective requested key is an explicit error. These methods reject legacy-profile use. After activation, `eth_sendRawTransaction` cannot admit bare transactions on the hybrid profile.

## Transport and resource limits

Native P2P block synchronization carries the committed extension in the existing opaque header. A receiving QTSOS node verifies the authentication data and re-executes the block. No new top-level block-body format is required.

**Pending witness gossip is not implemented.** Raw transaction announcements are suppressed on the hybrid profile to avoid distributing transactions stripped of their mandatory proofs. Submit envelopes directly to the intended validator, or persist them on a staging node that will itself become a validator. A permanent read-only RPC node does not forward these envelopes. This limitation must be resolved before a general RPC-to-validator network rollout.

Consensus limits for this local profile are:

| Resource | Limit |
| --- | --- |
| Authentication extension | 64 KiB per block |
| Witnesses | 16 per block |
| Registry transactions | 8 per block |
| Total transactions | 64 per block |
| Original transaction payload | 1 MiB |
| Registration calldata | 32 KiB |
| Registry certificate history | 256 certificates, 8 MiB serialized input |
| Witness validity | Inclusive range, at most 10,000 blocks wide |

These are fixed, finite laboratory limits, not public-network throughput targets or an unbounded registry design. Pending proof transport, scalable authenticated registry storage, cost metering and larger workloads need separately specified rules and validation.

## Local acceptance and remaining work

```sh
cargo test -p qtsos-protocol -p qtsos-chain -p qtsos-node \
  --all-features --release --locked --test hybrid_chain
cargo build -p qtsos-node --no-default-features --release --locked \
  --bin qtsos --example interop-fixture
python3 tools/verify/hybrid_chain_local.py --previous PREVIOUS_QTSOS_BINARY
```

Tests cover independent literal framing, stripped/invalid proofs under a valid classical certificate, atomic rejection, future-height enrollment, fee binding, prior-key rotation, registry restart/audit, state-window conversion, forced process-exit pool recovery, witness refresh lifetime, HTTP/WS admission, native peer re-execution and loopback restrictions. The executable harness additionally compares all blocks and receipts through its target height and checks that an older client can still open the separately generated legacy database. A previous client that already supports the transaction profile must also read and audit its same database; a client predating that profile must reject it.

Hybrid **consensus** signatures through the independent signer and its anti-double-sign journal are now implemented in a [separate local profile](hybrid-consensus.md). Remaining milestones include bounded authenticated pending-witness gossip, broader validator/fault scenarios, and account/contract wallet migration. Existing-chain activation needs an explicit migration specification and a separately authorized rehearsal. Historical five-validator handover reports do not validate this new binary or profile. Current work connects no production peers and makes no whole-network or AI attack-resistance claim.
