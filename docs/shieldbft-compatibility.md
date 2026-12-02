# ShieldBFT Naming and Existing-Chain Compatibility

ShieldBFT is the public name of the QTSOS validator consensus engine. This update
changes presentation and adds command aliases. It preserves the existing chain's
validation rules, encoded blocks, signed messages, and persistent identities.

## Public Interfaces

| Surface | Current presentation |
| --- | --- |
| `qtsos capabilities` | `consensus: ShieldBFT`, implementation `QTSOS ShieldBFT / London` |
| Committed-block log | `QTSOS committed #... (ShieldBFT quorum, execution verified)` |
| Validator errors and command descriptions | ShieldBFT |
| Validator administration | `qtsos shieldbft validators`, `vote`, `discard-vote`, `pending-votes` |
| Local vote-administration option | `--shieldbft-vote-rpc` |

The original `qtsos qbft ...` command and `--qbft-vote-rpc` option remain accepted
as hidden aliases. The new commands use the same established RPC methods, so they
can also administer a previous compatible client.

## Repository Layout

Current source, test, fixture, tool and documentation paths use ShieldBFT or
storage-import naming. The canonical Rust module is
`qtsos_protocol::shieldbft`; `qtsos_protocol::qbft` remains a hidden re-export
for existing Rust integrations.

The optional importer is the `qtsos-storage-import` package in
`crates/storage-import`. Enable it with `--features storage-import`. The previous
`--features besu-import` flag forwards to the same feature.

Historical validation files have been relocated without changing their recorded
payloads. Upstream source URLs, hashes, copyright and license records remain
attributed to their original sources. Runtime storage names and protocol fields
listed below remain stable independently of repository paths.

The repository path migration has its own [validation summary](test-results/path-renaming-validation.json) and [cross-version resumption report](test-results/path-renaming-local.json).

## Preserved Compatibility Contracts

- **Genesis and chain identity:** the `config.qbft` key, genesis bytes and hash,
  chain ID, fork configuration, and database rule fingerprints are unchanged.
- **Consensus:** proposer selection, quorum calculation, validator voting, epoch
  handling, round changes, commit certificates, and signing payloads are unchanged.
- **Networking:** RLPx, eth/68, the `istanbul/100` capability, message identifiers,
  RLP encoding, and signature recovery rules are unchanged.
- **RPC:** existing `qbft_*` methods and the `rpc_modules.qbft` module remain
  available. Existing capability keys `services.qbft_vote_rpc` and
  `validation.qbft_commit_certificates` retain their meanings.
- **Storage and signing:** the database schema, persisted engine/profile IDs,
  `qbft-journal` directory and `QTSOS_QBFT_SIGNER_V1` format are unchanged.
  Existing signing records, high-water marks, fencing epochs and rollback anchors
  continue to apply.

The naming update does not require a new genesis, database conversion, signing
history reset, or consensus activation height. Preserve existing signing state
when replacing the executable.

Post-quantum interfaces remain reserved. The capabilities output continues to
report `post_quantum_implemented: false` and `ai_security_claim: false`.

## Local Verification

Run the workspace regression suite:

```sh
cargo test --workspace --all-features --release --locked
cargo build -p qtsos-node --release --locked
cargo build -p qtsos-node --release --locked --example interop-fixture
```

The branding regression tests check command help, capabilities, both command/flag
spellings, the stable protocol profile, and unchanged five-validator quorum
requirements.

To verify an actual executable replacement, retain a default-build executable
from the initial recovery snapshot or the previous release, then run:

```sh
python3 tools/verify/branding_compatibility.py \
  --previous /path/to/previous/qtsos \
  --current target/release/qtsos \
  --fixture target/release/examples/interop-fixture
```

The harness creates an independent chain with ID 188868 and public test keys.
All RPC and P2P listeners use `127.0.0.1`; no production peer is accepted. It checks:

1. A previous-client validator produces blocks and a current-client reader
   independently synchronizes and executes them.
2. The current client accepts both administration command spellings against the
   previous client's established RPC.
3. The current validator reuses the previous database and signing journal.
4. Previous and current readers agree on block hashes, execution roots, gas,
   transactions and receipts; both executables audit the frozen databases.
5. The previous executable resumes the database and journal written by the
   current client, without rolling back signing state.
6. Owned processes exit and local test ports close.

Results are written to
[`test-results/shieldbft-branding-local.json`](test-results/shieldbft-branding-local.json).
