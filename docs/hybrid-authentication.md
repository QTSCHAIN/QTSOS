# QTS Hybrid Authentication v1

QTSOS implements an experimental offline hybrid authentication protocol using the pinned `fips204` 0.5.0 implementation of **ML-DSA-65** and existing secp256k1 authorization. It includes an encrypted PQ keystore, address-to-key certificates, authenticated key-history snapshots, bounded detached witnesses and verification under explicit caller-supplied context.

The standalone commands verify cryptography against caller-pinned snapshots. The subsequent [QTS Hybrid Transactions v1 profile](hybrid-chain.md) integrates transaction witnesses and header-committed key history into a **distinct local chain**, with pool/import enforcement, paid enrollment, persistence and native block synchronization. The default compatible profile still accepts its original transaction format. The subsequent [hybrid consensus profile](hybrid-consensus.md) also enforces validator messages and finalized commit certificates through the independent signer. Pending-witness gossip and contract signature migration are not implemented; the top-level `post_quantum_implemented` capability remains false for whole-system protection.

## Algorithm and dependencies

Suite `1` is the QTSOS suite identifier for classical secp256k1 authorization combined with pure external ML-DSA-65. It is not an IANA algorithm identifier. ML-DSA-65 public keys are 1,952 bytes and signatures are 3,309 bytes, following [NIST FIPS 204](https://nvlpubs.nist.gov/nistpubs/FIPS/NIST.FIPS.204.pdf). The backend is [fips204 0.5.0](https://docs.rs/fips204/0.5.0/fips204/), pinned by version and Cargo checksum; QTSOS does not implement lattice arithmetic itself.

Each PQ key starts from a fresh 32-byte OS CSPRNG seed, independent of the classical private key. Signing uses the backend's randomized FIPS 204 interface. Secret backend objects zeroize on drop and the adapter exposes no secret serialization or Debug interface. This integration and its protocol have not received an independent production security review or FIPS module validation. Algorithm implementation does not establish resistance of the entire client or network, and no AI attack-resistance claim is made.

## Original authorization is preserved

For transaction witnesses, the payload is the **complete original signed raw transaction**, including its original ECDSA authorization. The decoder validates that authorization and requires a protected chain ID and the bound signer. Legacy/type-1/type-2 transactions are supported. The raw transaction and its Ethereum transaction hash remain unchanged; appending bytes to Ethereum transaction RLP is not the protocol.

For consensus witnesses, the payload is the original classical signing preimage and a separate original 65-byte recoverable signature. The ECDSA signature must recover the context signer from `Keccak256(payload)`. The CLI requires an existing signature file and does not create classical consensus seals or bypass the independent signer's journal. Proposal, prepare, commit and round-change are distinct purposes. Full message decoding, validator membership, proposal correctness, certificates and anti-double-sign state are responsibilities of the consensus integration, which is now implemented only by the explicitly configured [local consensus profile](hybrid-consensus.md). Standalone witness verification alone does not perform those checks.

The ML-DSA signature binds the context, expiry, original payload and original classical signature bytes. A transaction's original signature is already inside its payload. Both cryptographic checks are mandatory for `HybridEnvelope::verify_at`; missing or invalid proofs never return a classical-only success. This verifies authorization, not a transaction's current balance/nonce/gas/state validity. Normal chain processing must still consume the original transaction and enforce its nonce. Re-verifying the same witness is not a stateful replay-consumption mechanism.

Asset authorization inside contracts is a separate migration surface. Existing contracts that authorize EIP-712 messages or [ERC-2612 permits](https://eips.ethereum.org/EIPS/eip-2612) through `ecrecover` remain classical: another valid transaction can relay a contract-level signature. EIP-712 data encoding itself does not provide PQ verification. Even the local profile's mandatory hybrid EOA transaction boundary will not automatically upgrade those contract rules. Contract wallets can define their own validation through [ERC-1271](https://eips.ethereum.org/EIPS/eip-1271), but they still need an implemented PQ verifier, key lifecycle and migration. Existing EVM signature semantics are not changed by this protocol.

## Domain and validity rules

The context contains the genesis hash, chain ID, protocol version, purpose, signer, key epoch, starting/exact height and round. Version 1 is the only supported protocol version. Unknown purposes and algorithm suites fail explicitly.

- Transactions use round zero and an inclusive `[from_height, valid_until]` range, at most 10,000 blocks wide. Inclusion height does not need to be known when the witness is signed.
- Consensus witnesses have one exact height and round; `valid_until` equals that height. Supported rounds fit the current engine's signed 32-bit range. Purpose ID 6, `commit_seal`, authenticates a finalized header commit preimage separately from the outer Commit message; it uses the same exact-height envelope rules.
- The verifier takes the chain/key registry, policy activation height, evaluation height, expected purpose and expected round from the caller. It does not infer trust or activation from the witness.
- The registry must match both chain ID and genesis hash. The selected key epoch must be active at the evaluation height. Rotation can therefore invalidate an unexpired transaction witness signed under the old epoch.
- `HybridPolicy` is the standalone verifier policy. Existing `AuthenticationPolicy::HybridRequired` remains rejected at activation by the legacy chain verifier because that legacy profile does not enforce hybrid witnesses. The presence of an implemented algorithm never changes legacy chain acceptance implicitly.

## Canonical witness format

The binary envelope is `QTSHA001`, followed by these fields. Integers are unsigned big endian and byte lengths are exact. There are no optional trailing fields.

| Field | Size |
| --- | --- |
| Magic | 8 bytes |
| Wire version, suite | 2 bytes each |
| Genesis hash | 32 bytes |
| Chain ID, protocol version | 8 bytes, 4 bytes |
| Starting/exact height, round | 8 bytes each |
| Purpose, signer, key epoch | 1 byte, 20 bytes, 8 bytes |
| Valid-until height | 8 bytes |
| Payload length, payload | 4 bytes, then that many bytes |
| Classical signature length, proof | 1 byte, then 0 bytes for transactions or 65 for consensus |
| ML-DSA-65 signature | 3,309 bytes |

The signed ML-DSA message uses FIPS context `QTSOS-HYBRID-AUTH-V1`. Its transcript starts with `QTSOS.HYBRID.TRANSCRIPT` plus a zero byte, version u16 and suite u16, then genesis hash, chain ID, protocol version, height, round, purpose, signer and key epoch in the same encodings above. It then includes a u32 length and message bytes (`valid_until` u64 followed by the original payload), followed by a u8 classical signature length and its original bytes. These explicit lengths avoid ambiguous concatenation. The envelope decoder validates canonical framing and classical authorization; decoding/inspection alone does not authenticate the PQ signature.

Limits are 1 MiB of original payload, 1 MiB + 4,096 bytes of envelope, 256 registry certificates and 8 MiB of input registry JSON. Larger original transactions/blocks need a separately specified resource policy before hybrid network admission can cover them. Truncation, trailing bytes, unsupported encodings and resource overflow fail explicitly.

## Enrollment and rotation

A key-binding certificate contains version, suite, chain identity, classical signer address, sequential epoch, effective height, full ML-DSA public key, canonical low-S classical signature, new-key proof of possession and, for rotation, prior-key approval.

The classical binding preimage begins with `QTSOS.KEY.BINDING` plus a zero byte, then version u16, suite u16, genesis hash, chain ID u64, signer address, epoch u64, effective height u64 and the 1,952-byte public key. The classical owner signs its Keccak256 digest. The new key signs the full preimage plus the original classical signature using FIPS context `QTSOS-KEY-BIND-V1`. For rotation, the prior key signs that message plus the new-key proof using FIPS context `QTSOS-KEY-ROTATE-V1`.

The first certificate must have epoch one and no previous-key proof. Later certificates require exactly the next epoch, a strictly later effective height and approval by the preceding registered PQ key. Registration observation heights are nondecreasing and cannot exceed the certificate's effective height. All checks complete before any registry mutation. Historical keys remain queryable before their replacement height.

There is no classical-only reset path. Rotation requires the prior PQ key; losing it is not resolved by presenting a classical signature alone. A future chain/account recovery policy must preserve its stated authentication requirements rather than silently removing the PQ check.

Snapshots replay and authenticate every certificate when loaded. A caller must additionally pin their canonical **SHA3-384 registry digest** from a trusted source. The digest covers a registry domain, chain identity, entry count, ordered registration heights and complete signed certificates; it is independent of JSON whitespace and key ordering. The CLI requires `--registry-hash` for every operation that trusts a snapshot, and emits a new snapshot rather than overwriting its input.

Version-1 standalone snapshots are authenticated **local history**, not a hardware rollback counter or a distributed registry. The distinct local chain profile uses version-2 snapshots with genesis bootstrap keys and a header-committed digest; its persistence and trust rules are specified in the [chain guide](hybrid-chain.md). Replacing a file with an old valid snapshot is detected only if the caller retains the newer trusted digest; replacing both the file and its supposedly trusted digest is outside this protection. Initial enrollment must occur while the classical owner is still trusted. An attacker who already controls the classical key can produce a competing first enrollment; an existing trusted PQ binding and prior-key rotation approval address a different, later stage. Activation on an existing chain still requires an explicit migration specification and governance rules; the separate local genesis profile does not activate an existing chain.

## Encrypted PQ keystores

`QTSOS_PQ_KEYSTORE_V1` stores the 32-byte seed under AES-256-CTR, with a random 16-byte IV and random 32-byte salt. PBKDF2-HMAC-SHA384 derives 64 bytes in 600,000 iterations: the first 32 encrypt and the remaining 32 authenticate. HMAC-SHA384 covers a keystore domain, suite, public key, iteration count, salt, IV and encrypted seed. The format, cipher and KDF names are fixed and validated. The loader bounds the KDF to 600,000..2,000,000 iterations and checks the MAC before decryption, then confirms the public key against the decrypted seed.

Secret files must be regular private files on Unix; symlinks and group/other permissions are rejected. New files use mode 0600, exclusive creation and synchronized writes. Seeds/passwords are not returned by commands. PQ keys have a separate keystore and password interface from Ethereum V3 keys. Local filesystem attacks, password recovery, hardware protection and network signer ownership require their own controls and review.

Keep keystores and passwords under an ignored private directory such as `.local/`, or use the ignored `.pq-keystore` extension. Public registry snapshots and binding certificates contain public keys and proofs, while encrypted private seed files remain recovery material and are not source artifacts.

## Commands and local acceptance

```sh
qtsos auth --help
qtsos auth keygen --pq-keystore NEW_PQ_FILE --pq-password-file PRIVATE_PASSWORD_FILE
qtsos auth init-registry --genesis LOCAL_GENESIS --out EMPTY_REGISTRY
qtsos auth bind --registry REGISTRY --registry-hash TRUSTED_HASH \
  --pq-keystore PQ_FILE --pq-password-file PRIVATE_PASSWORD_FILE \
  --wallet-keystore CLASSICAL_V3_FILE --wallet-password-file CLASSICAL_PASSWORD_FILE \
  --epoch 1 --effective-height 0 --out BINDING_CERTIFICATE
qtsos auth apply-binding --registry REGISTRY --registry-hash TRUSTED_HASH \
  --binding BINDING_CERTIFICATE --registered-at 0 --out NEW_REGISTRY
qtsos auth sign --registry NEW_REGISTRY --registry-hash NEW_TRUSTED_HASH \
  --pq-keystore PQ_FILE --pq-password-file PRIVATE_PASSWORD_FILE \
  --purpose transaction --payload RAW_TRANSACTION_HEX_FILE --hex-payload \
  --from-height 10 --valid-until 30 --out WITNESS_FILE
qtsos auth verify --registry NEW_REGISTRY --registry-hash NEW_TRUSTED_HASH \
  --envelope WITNESS_FILE --purpose transaction --at-height 15
```

Rotation uses `auth bind --epoch 2` with `--previous-keystore` and `--previous-password-file`, followed by `apply-binding` to a new snapshot. Consensus signing uses a binary preimage, `--classical-signature ORIGINAL_SIGNATURE_HEX_FILE`, the exact `--from-height`, `--round` and expected purpose. Its validity defaults to the exact height. `auth inspect` returns public metadata with `pqVerified: false`; `auth verify` returns explicit authorization evidence and flags that chain admission, transaction state and validator membership have not been checked.

```sh
cargo test -p qtsos-protocol --release --locked --test hybrid_auth
cargo test -p qtsos-node --all-features --release --locked --test hybrid_auth
cargo build -p qtsos-node --no-default-features --release --locked --bin qtsos --example interop-fixture
python3 tools/verify/hybrid_auth_local.py
```

The pinned [NIST ACVP fixture](../tests/fixtures/mldsa65-acvp-reference.json) includes three key-generation references and all fifteen external pure ML-DSA-65 signature-verification cases in the selected official group. Expected public-key digests/outcomes come from NIST, rather than the QTSOS signer. Its immutable Git blob IDs and source SHA-256 hashes are recorded. Protocol/CLI tests cover transaction preservation, four consensus purposes, context substitutions, proof stripping, rotation/history, malformed input, keystore metadata/passwords/permissions and trusted snapshot pinning. These finite checks do not establish whole-network or production security.

## Remaining integration

The local transaction-chain integration is specified in [QTS Hybrid Transactions v1](hybrid-chain.md). It now supplies header-committed registry history and witnesses, transaction-pool and block-import enforcement, atomic state/registry persistence and native block transport under a distinct genesis. Registration transactions themselves require a full-transaction PQ witness so their nonce and fee fields remain protected.

The [local consensus profile](hybrid-consensus.md) now integrates hybrid validator messages and finality proofs with the independent signer, guarded persistence, fencing and backup recovery. Remaining work includes pending-witness P2P gossip, EOA and contract-level wallet/permit migration, scalable registry storage and metering, broader fault/load validation, and coordinated existing-chain activation. Old nodes cannot enforce mandatory rules simply because original classical transaction bytes remain readable. The legacy profile remains compatible until a separately specified upgrade. Public-chain economics, additional consensus engines and unrelated RPC gaps remain separate development items.
