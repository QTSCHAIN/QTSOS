# QTSOS

**The Rust client for QTS Chain — QUANTUMFLUX SHIELD.**

EVM execution. Built for throughput. Designed for fast finality.

QTS Chain is a blockchain system focused on high transaction throughput, fast confirmation, and a path to post-quantum security. QTSOS brings together smart contract execution, validator consensus, peer-to-peer networking, persistent state, and developer APIs in a Rust client.

The project combines familiar EVM tooling with its own node architecture, storage layout, and operational lifecycle. Its long-term direction is an openly developed network with verifiable execution and cryptographic agility.

## Design Goals

- **High throughput:** efficient transaction admission, bounded networking, incremental state updates, and atomic block commits.
- **Fast finality:** validator-driven confirmation with explicit quorum certificates and independently verified execution.
- **EVM compatibility:** smart contracts, signed transactions, JSON-RPC, and WebSocket subscriptions through familiar interfaces.
- **Post-quantum evolution:** a staged authentication upgrade covering both validator consensus and user assets.
- **Operational reliability:** persistent transaction pools, independent signing, recovery controls, health checks, and metrics.

## ShieldBFT Consensus

**ShieldBFT — Shield Byzantine Fault Tolerance** is the project name for the QTSOS validator consensus engine.

The current engine uses authenticated proposals, prepare and commit votes, round changes, and quorum certificates. Each node verifies the certificate and executes the block before committing the resulting state. Validator membership changes are recorded through the chain's voting rules.

Finality depends on the active validator set, its required quorum, and the protocol's fault assumptions. Confirmation latency also depends on the configured block interval, network conditions, and validator availability.

ShieldBFT is the engine's project identity. Future changes to its consensus rules will require a versioned specification, explicit activation, and validation across participating nodes.

Command naming and existing-chain compatibility are documented in the [ShieldBFT compatibility guide](docs/shieldbft-compatibility.md).

## Core Capabilities

| Area | Current implementation |
| --- | --- |
| EVM execution | REVM-based execution with the Berlin/London profile; legacy, access-list, and dynamic-fee transactions; contract deployment, calls, events, and receipts |
| Block verification | Parent linkage, transaction authorization, consensus certificates, gas usage, logs bloom, transaction roots, receipt roots, and state roots |
| Persistent state | QTSOS database schema over RocksDB, incremental Merkle Patricia Trie updates, atomic commits, synchronous write-ahead logging, restart checkpoints, and a configurable persisted historical-state window |
| Networking | Native encrypted RLPx connections, eth/68 sessions, static peers, block synchronization, and transaction propagation |
| Transaction pool | Admission checks, pending and queued transactions, fee-based replacement, resource limits, expiry, persistence, and restart revalidation |
| Developer APIs | HTTP and WebSocket JSON-RPC; accounts, blocks, transactions, receipts, logs, read-only calls, gas estimation, and signed transaction submission |
| Access lists | Bounded London opcode discovery at retained state; seeded lists, nested calls, creation, explicit failure reporting and gas measured with the returned list |
| Polling filters | Log, block and pending-transaction filters; incremental polling, full log queries, cancellation, idle expiry and bounded admission history |
| Live subscriptions | `newHeads`, `logs`, `newPendingTransactions`, cancellation, and slow-connection limits |
| Signing and operations | Encrypted keystores, offline transaction signing, an independent signer, double-sign protection, controlled handover, health checks, and Prometheus metrics |
| Experimental hybrid authentication | ML-DSA-65 witnesses preserving classical authorization; encrypted PQ keys and key rotation; opt-in loopback transaction and consensus profiles with committed registry, mandatory witnesses, independent hybrid signing and anchored recovery |

High throughput and fast confirmation are engineering goals. Public TPS, latency, and capacity benchmarks have not yet been established; results depend on workload, hardware, network topology, and configuration.

## Post-Quantum Security

Post-quantum security is a core development direction for QUANTUMFLUX SHIELD. The planned scope covers **validator authentication and consensus messages**, as well as **user transaction authorization and asset control**.

The intended migration uses hybrid authentication: retain the existing classical signature and add a post-quantum signature bound to the same operation. Once activated, the policy must require both verifications. The signed context must identify the chain, signer, payload, protocol version, and replay-protection fields.

The roadmap includes:

1. **Algorithm evaluation:** assess standardized signature schemes such as [ML-DSA, FIPS 204](https://csrc.nist.gov/pubs/fips/204/final) and [SLH-DSA, FIPS 205](https://csrc.nist.gov/pubs/fips/205/final), including signature sizes, verification cost, and network overhead.
2. **Consensus protection:** authenticated validator key registration, hybrid consensus signatures, key rotation, and recovery procedures.
3. **Asset protection:** account-to-key binding, hybrid transaction authorization, wallet integration, and explicit migration rules.
4. **Network activation:** deterministic version and height-based activation, compatibility testing, performance measurement, and independent security review.

**Current status:** [QTS Hybrid Authentication v1](docs/hybrid-authentication.md) implements ML-DSA-65 signing/verification, encrypted independent keys and authenticated binding/rotation. [QTS Hybrid Transactions v1](docs/hybrid-chain.md) adds a distinct, opt-in local genesis profile: header-committed key history and transaction witnesses, paid enrollment/rotation, mandatory pool/import verification, crash-safe witness persistence and native P2P block re-execution. Original raw transaction bytes and hashes remain unchanged. The default legacy profile retains its existing rules and database compatibility.

[QTS Hybrid Consensus v1](docs/hybrid-consensus.md) adds mandatory hybrid Proposal/Prepare/Commit/RoundChange authentication, authenticated embedded proofs and self-contained PQ commit certificates under a second distinct local genesis profile. Classical and PQ keys remain in the independent signer; complete hybrid messages are persisted to its primary/anchor before release. Fencing, prepared locks, backup recovery and rollback refusal continue to apply. Nodes revalidate hybrid finality during block synchronization.

Pending-witness gossip, contract-level wallet/permit migration and existing-chain activation remain incomplete. Submit local-profile envelopes directly to a validator; read-only RPC nodes do not forward them. Both profiles are restricted to loopback and finite laboratory resource limits. `capabilities` reports each scope separately; `post_quantum_implemented` remains false for whole-system protection. No independent production security review or whole-network or AI attack-resistance claim is made.

## Getting Started

### Requirements

- Rust 1.91.1
- A C/C++ toolchain, Clang/libclang, CMake, and pkg-config for native dependencies
- Git

### Build

```sh
git clone https://github.com/QTSCHAIN/QTSOS.git
cd QTSOS
cargo build -p qtsos-node --release --locked
./target/release/qtsos --help
```

### Run a Local Node

```sh
./target/release/qtsos init \
  --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/dev-chain

./target/release/qtsos run \
  --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/dev-chain \
  --node-dir .local/dev-node \
  --network-id 88868 \
  --p2p-listen 127.0.0.1:30303 \
  --http-listen 127.0.0.1:8545
```

This example starts a non-signing node with the bundled chain configuration and local listeners. Block production requires authorized validators; synchronization requires configured peers. A separate development network should use its own genesis and test keys.

| Endpoint | Purpose |
| --- | --- |
| `http://127.0.0.1:8545` | HTTP JSON-RPC |
| `ws://127.0.0.1:8545/ws` | WebSocket JSON-RPC and subscriptions |
| `http://127.0.0.1:8545/health/live` | Process liveness |
| `http://127.0.0.1:8545/health/ready` | Node readiness |
| `http://127.0.0.1:8545/metrics` | Prometheus metrics |

```sh
curl -sS http://127.0.0.1:8545 \
  -H 'Content-Type: application/json' \
  --data '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}'
```

## Development Status

The current release is **v0.5.0, a development preview**. Core execution, storage, networking, transaction processing, RPC, and active validator functions have been exercised on local test networks. Validation records cover state and receipt consistency, validator handover, transaction pool recovery, signer safeguards, WebSocket subscriptions, and large-message transport.

Historical balance, nonce, code, storage, account/storage proofs, calls and gas estimation are available within an explicitly retained state window. The default retains one state; larger windows are opt-in and do not recover pruned history. The [RPC compatibility matrix](docs/rpc-compatibility.md) lists supported methods, parameters and limitations.

Further work includes public performance benchmarks, sustained-load and fault testing, broader EVM fork support, archive state and broader RPC coverage, networking improvements, distributed signer availability, and post-quantum authentication. Production deployment and independent security review remain release milestones.

The [development inventory](docs/development-status.md) separates missing features, partial implementations, reserved interfaces, rule decisions and validation gaps, and records the recommended implementation order. Its RPC counts are generated from the runtime catalog; no overall completion percentage is claimed.

## Build Checks

```sh
cargo fmt --all --check
python3 tools/verify/rpc_matrix.py --check
python3 tools/verify/development_status.py --check
cargo check -p qtsos-node --no-default-features --locked
cargo clippy --workspace --all-targets --all-features --release --locked -- -D warnings
cargo test --workspace --all-features --release --locked
```

## Documentation

English operational references:

- [RPC compatibility matrix](docs/rpc-compatibility.md)
- [Development inventory and next acceptance milestones](docs/development-status.md)
- [Historical state, pruning and local format rollback](docs/state-history.md)
- [Block receipts, transaction indices and state proofs](docs/rpc-proofs.md)
- [Polling filter lifecycle, limits and recovery](docs/rpc-filters.md)
- [Access list generation, gas and simulation limits](docs/rpc-access-list.md)
- [Hybrid authentication protocol, keys, rotation and activation limits](docs/hybrid-authentication.md)
- [Local hybrid transaction chain, registry, admission and transport limits](docs/hybrid-chain.md)
- [Hybrid consensus, independent signing and anchored recovery](docs/hybrid-consensus.md)
- [ShieldBFT compatibility](docs/shieldbft-compatibility.md)

Additional detailed guides are available in Chinese:

- [Project terminology](CONTEXT.md)
- [Architecture](docs/adr/0001-independent-client.zh-CN.md)
- [Database and execution](docs/qtsos-database-execution.zh-CN.md)
- [Networking, transaction pool, and RPC](docs/qtsos-network-rpc.zh-CN.md)
- [WebSocket subscriptions](docs/websocket-subscriptions.zh-CN.md)
- [Independent signer and recovery](docs/independent-signer.zh-CN.md)
- [Validation records](docs/test-results/)
- [Git updates and recovery](docs/git-workflow.zh-CN.md)

## Contributing

Use a feature branch, describe the intended behavior, and include relevant validation with each change. Consensus and authentication changes should document their activation rules, compatibility impact, and recovery behavior.

## License

QTSOS is licensed under [Apache-2.0](LICENSE). Third-party components and test data retain their respective licenses and attribution; see [NOTICE](NOTICE) and the license files alongside those components.
