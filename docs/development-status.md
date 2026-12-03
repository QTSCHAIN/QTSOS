# QTSOS Development Inventory

As of 2026-12-03. QTSOS client only; current development preview; all new validation is local, production connections remain disabled, and explorer work is excluded.

Generated from `docs/development-status.json` and the runtime RPC catalog by `tools/verify/development_status.py`.

This is a scoped engineering backlog, not an exhaustive feature count or a completion percentage. Reserved interfaces do not count as implementations; earlier local acceptance does not establish production readiness.

## RPC coverage

The catalog contains 62 methods: 26 supported, 25 partial, 3 conditional, and 8 unsupported.

Unsupported methods: `admin_peers`, `debug_traceCall`, `debug_traceTransaction`, `eth_sendTransaction`, `eth_sign`, `eth_signTransaction`, `personal_unlockAccount`, `trace_transaction`.

Intentionally disabled node-custody endpoints: `eth_sendTransaction`, `eth_sign`, `eth_signTransaction`, `personal_unlockAccount`. This is a deliberate non-custodial node policy, not a request to enable remote wallet access. Encrypted local keystores, offline transaction signing, eth_sendRawTransaction and the independent validator signer already exist.

See the [RPC matrix](rpc-compatibility.md) for each method's parameters, limits and semantics. A supported count is not a conformance score for the entire Ethereum API.

## Implemented foundation

- Independent database, full London block execution and verification of state/receipt/transaction roots, gas and logs; atomic commits and restart/audit controls.
- Native encrypted static-peer P2P sync and transaction propagation; active ShieldBFT proposal/vote/round-change processing and validator membership voting.
- Persistent pending/queued transaction pool, local encrypted wallets and offline signing; independent signer, fencing, backup/restore and controlled handover.
- HTTP/WebSocket RPC, three subscription types, polling filters, receipts, indexed transactions, state proofs and a configurable retained history window.
- Local replacement, rollback, partitions, large-message transport and differential test systems already exist. Their reports retain the original tested binary and scope.
- Access-list generation is implemented in this increment, with bounded fixed-point opcode tracing and no persistent state changes.

## Remaining work

17 scoped work items: 1 decision_required; 1 deferred; 8 not_implemented; 3 not_verified; 2 partial; 2 reserved.

`not_implemented` means the named feature is absent; `partial` means an existing implementation has explicit missing scope; `reserved` means only the interface exists; `decision_required` needs protocol/product rules; `not_verified` is a validation gap; `deferred` is outside the current authorization.

| ID / Priority | Area / Status | Gap and next acceptance | Evidence |
| --- | --- | --- | --- |
| RPC-01 / P1 | Call tracing / `not_implemented` | debug_traceCall and structured call-frame output are absent. Next: Implement a bounded call tracer with nested call/create/revert/error semantics at retained state; compare local reference traces. | [crates/node/src/rpc-compatibility.json](../crates/node/src/rpc-compatibility.json), [crates/chain/src/access_list.rs](../crates/chain/src/access_list.rs) |
| RPC-02 / P1 | Historical transaction tracing / `not_implemented` | debug_traceTransaction and trace_transaction are absent; post-block state alone cannot reconstruct a transaction pre-state. Next: Replay from a retained parent state through earlier transactions in the same block; fail explicitly when parent state is unavailable. | [crates/node/src/rpc-compatibility.json](../crates/node/src/rpc-compatibility.json), [crates/chain/src/simulation.rs](../crates/chain/src/simulation.rs) |
| RPC-03 / P1 | Peer inspection / `not_implemented` | admin_peers is absent; peer counts do not provide per-peer diagnosis. Next: Expose a bounded read-only peer view with capability/session/sync diagnostics and local connect/disconnect tests. | [crates/node/src/rpc-compatibility.json](../crates/node/src/rpc-compatibility.json), [crates/node/src/network/session.rs](../crates/node/src/network/session.rs) |
| RPC-04 / P2 | Simulation overrides / `not_implemented` | State/block overrides and a broader shared call-object schema are absent; nonce/type are currently specific to access-list generation. Next: Specify supported overrides, reject unknown fields, and prove no persistent state or consensus effects. | [crates/node/src/server.rs](../crates/node/src/server.rs), [docs/rpc-access-list.md](../docs/rpc-access-list.md) |
| RPC-05 / P2 | Pending state / `not_implemented` | There is no executed pending-state overlay; pending pool nonce is not a complete pending state or block. Next: Define deterministic pool ordering and shared pending block/state semantics before enabling pending simulations. | [crates/node/src/server.rs](../crates/node/src/server.rs), [crates/node/src/pool.rs](../crates/node/src/pool.rs) |
| EVM-01 / P3 | Fork schedule / `not_implemented` | Execution is restricted to the Berlin/London profile and transaction types 0/1/2; later fork rules and activation scheduling are absent. Next: Choose the target profile and versioned activation, then run official fork-boundary vectors and local reference execution. | [crates/protocol/src/spec.rs](../crates/protocol/src/spec.rs), [crates/protocol/src/transaction.rs](../crates/protocol/src/transaction.rs), [crates/chain/src/simulation.rs](../crates/chain/src/simulation.rs) |
| NET-01 / P2 | Peer discovery / `not_implemented` | Native static-peer networking exists; UDP discovery and automatic NAT traversal are absent. Next: Add bounded authenticated discovery, peer diversity/backoff policy, and local hostile/slow-peer scenarios. | [crates/node/src/network/mod.rs](../crates/node/src/network/mod.rs), [crates/node/src/network/session.rs](../crates/node/src/network/session.rs), [crates/node/src/main.rs](../crates/node/src/main.rs) |
| NET-02 / P2 | Fast synchronization / `not_implemented` | Native sync re-executes downloaded history; verified state snapshot/checkpoint bootstrap and snap sync are absent. Snappy frame compression is not state snap synchronization. Next: Specify checkpoint trust, authenticate state roots and downloaded trie data, and reject corrupt/incomplete snapshots before activation. | [crates/node/src/network/session.rs](../crates/node/src/network/session.rs), [crates/node/src/sync.rs](../crates/node/src/sync.rs), [crates/chain/src/lib.rs](../crates/chain/src/lib.rs) |
| STORE-01 / P1 | Storage lifecycle / `partial` | Incremental trie storage, pruning and a persisted state window exist; block-body/receipt retention, full archive mode and long-run capacity validation remain incomplete. Next: Define explicit archive/pruning policies, RPC availability errors and recovery; measure disk growth and crash behavior locally before deleting stored history. | [docs/state-history.md](../docs/state-history.md), [crates/chain/src/lib.rs](../crates/chain/src/lib.rs), [docs/test-results/state-history-validation.json](../docs/test-results/state-history-validation.json) |
| SIGN-01 / P2 | Signer availability / `partial` | An independent Unix-socket signer, single-authority fencing and retained anchors exist; authenticated cross-server transport, distributed HA and hardware rollback protection are absent. Next: Design authenticated ownership and failover, preserve one signing authority per validator, and test copied/rolled-back journals and network partitions. | [docs/independent-signer.zh-CN.md](../docs/independent-signer.zh-CN.md), [docs/test-results/signer-validation.json](../docs/test-results/signer-validation.json), [crates/node/src/main.rs](../crates/node/src/main.rs) |
| CONS-01 / P3 | Multiple consensus engines / `reserved` | ConsensusVerifier is a seam; the selector has only one implemented engine. Renaming ShieldBFT does not create another consensus algorithm. Next: Specify a second protocol, safety/liveness assumptions, genesis identity and activation rules; validate in a separate local chain before any migration. | [crates/protocol/src/shieldbft.rs](../crates/protocol/src/shieldbft.rs), [docs/shieldbft-compatibility.md](../docs/shieldbft-compatibility.md) |
| AUTH-01 / P3 | Hybrid post-quantum authorization / `reserved` | PostQuantumVerifier and policy/context types exist; concrete signing/verifying, registered key binding, key rotation and mandatory hybrid consensus/asset verification are absent. Next: Select an algorithm suite and domain-separated encoding, add key lifecycle and wallet/consensus enforcement, then test activation/downgrade/replay/size costs. | [crates/protocol/src/auth.rs](../crates/protocol/src/auth.rs), [README.md](../README.md) |
| PUBLIC-01 / P3 | Public network rules / `decision_required` | Public validator admission, governance, incentives and accountability have no approved network specification. Existing validator voting is not open membership. Next: Choose the trust and admission model, emergency governance and economics; staking/rewards/slashing are design options rather than mandatory assumptions. | [crates/protocol/src/spec.rs](../crates/protocol/src/spec.rs), [crates/protocol/src/shieldbft.rs](../crates/protocol/src/shieldbft.rs), [README.md](../README.md) |
| QA-01 / P1 | Sustained load and capacity / `not_verified` | Local functional and large-message tests exist; public reproducible TPS/latency, sustained disk growth and multi-host adversarial-load targets are not established. Next: Define hardware/workload/quorum assumptions and pass/fail thresholds; run local bounded-duration soak, memory/disk and slow-peer/pool/RPC stress with immutable reports. | [docs/test-results/large-transport-validation.json](../docs/test-results/large-transport-validation.json), [README.md](../README.md) |
| QA-02 / P2 | Independent security review / `not_verified` | No independent production security review is established for consensus, storage recovery, signer fencing or public RPC exposure. Next: Freeze a release candidate, resolve findings and repeat deterministic fault/recovery checks with external review evidence. | [README.md](../README.md), [docs/independent-signer.zh-CN.md](../docs/independent-signer.zh-CN.md) |
| QA-03 / P1 | Latest complete local handover / `not_verified` | Five-validator replacement/rollback acceptance already exists for earlier builds; it has not been repeated for every later RPC increment. Next: After the next core milestone, pin the latest default binary and rerun the full local five-reference-to-five-QTSOS handover, receipts/state differential, partition and signer recovery suite. | [docs/test-results/health-validation.json](../docs/test-results/health-validation.json), [docs/test-results/signer-takeover-local.json](../docs/test-results/signer-takeover-local.json), [tools/interop/takeover.py](../tools/interop/takeover.py) |
| RELEASE-01 / P4 | Production handover / `deferred` | Full production history and real-server validator replacement remain unverified and outside the current local-only authorization. Next: Keep production connections disabled; require a separately authorized fixed checkpoint/history audit, operator plan and rollback rehearsal when that scope is reopened. | [README.md](../README.md), [docs/test-results/health-validation.json](../docs/test-results/health-validation.json) |

## Recommended implementation order

1. Complete bounded debug_traceCall first, then historical transaction replay/tracing; these make contract failures and explorer internal calls diagnosable.
2. Add peer inspection and reproducible sustained-load/storage measurements, then rerun the complete local five-validator handover with the pinned latest binary.
3. Develop explicit storage retention and verified synchronization improvements, followed by discovery, pending-state/override support and signer availability as needed.
4. Define public-network rules before choosing additional consensus engines or later EVM forks; implement each through explicit versioned activation.
5. Implement and independently review hybrid post-quantum authorization as a concrete protocol change; do not claim resistance from interfaces or branding.
6. Consider production replay and staged replacement only under a new explicit authorization; all current work stays local.

## Current increment

eth_createAccessList moved from unsupported to partial. It supports retained historical state, seeded/normalized access lists, explicit creation nonce, nested calls/reverts and measured gas for the returned list. It rejects unsupported fields, over-budget execution and nonconvergence. Consensus and database formats are unchanged.

Current validation: [access-list validation](test-results/access-list-validation.json). Prior local takeover evidence is historical; it must not be relabeled as a run of the latest binary.
