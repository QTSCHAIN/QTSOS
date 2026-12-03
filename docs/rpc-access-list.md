# Access List Generation

`eth_createAccessList(transaction, block?)` is available on HTTP and WebSocket, including batches. It simulates a London transaction against the selected retained post-block state and returns `accessList`, hex-quantity `gasUsed` and an optional `error` string. The method is marked **partial** in the [RPC matrix](rpc-compatibility.md) because later fork fields, pending state and overrides are not supported.

```json
{"jsonrpc":"2.0","id":1,"method":"eth_createAccessList","params":[{"from":"0x0000000000000000000000000000000000000050","to":"0x0000000000000000000000000000000000000070","gas":"0x186a0"},"latest"]}
```

## Discovery and gas

The inspector collects SLOAD/SSTORE keys, BALANCE, EXTCODE operations, CALL/CALLCODE/DELEGATECALL/STATICCALL targets and SELFDESTRUCT beneficiaries. Storage is attributed to the execution context, including delegate calls. Accesses from reverted child calls remain in the result. London coinbase access is cold unless explicitly listed; only the active London precompiles are excluded.

The sender, top-level recipient (or derived creation address), and precompiles do not need account-only entries because they are protocol-warm. Storage accesses at those addresses still produce entries. Seed entries are merged, sorted and deduplicated; irrelevant seed entries can remain. This follows the [execution API access-list contract](https://github.com/ethereum/execution-apis/blob/main/src/eth/execute.yaml).

Adding entries changes gas and can change a gas-dependent execution path. The implementation repeats execution from the same pinned state with the accumulated list, until the list stops changing. `gasUsed` is measured using exactly that returned list, including its intrinsic costs and refunds. It is not the gas used by the initial call, and it is not a guarantee that adding the list saves gas. London charges 2,400 gas per listed address and 1,900 per storage key; see [EIP-2930](https://eips.ethereum.org/EIPS/eip-2930).

No pass commits state, receipts, nonce, code or balance changes. Each pass uses a new database overlay. This applies to successful storage writes, contract creation, self-destructs and reverts.

## Transaction fields and state

The transaction accepts `from`, `to`, `value`, `data`/`input`, `gas`, `gasPrice` or dynamic fee fields, `chainId` and `accessList`, plus optional canonical-quantity `nonce` and `type`. Storage keys inside an input access list are exactly 32-byte hex data. When both `data` and `input` are supplied they must match. Fee families cannot be mixed; a supplied chain ID must match the chain.

An omitted nonce uses the sender nonce from the selected state. An explicit nonce overrides only the disposable simulation overlay; for creation, it determines the derived address. Nonces must fit u64 and allow incrementing. A valid u8 `type` is accepted and ignored for access discovery; it does not activate a new transaction envelope or EVM fork. Authorization and blob fields remain rejected. `eth_call` and `eth_estimateGas` retain their existing field restrictions and do not accept nonce/type.

Default gas is the lesser of 5,000,000 and the selected block gas limit. The shared simulator permits fee and sender-code conditions useful for read-only calls; omitted fee fields use zero for this method, while the BASEFEE opcode uses the selected header. Explicit value must be covered by the selected sender balance. Gas affordability and pool admission/finality are not established by this API. A generated list still needs normal wallet signing and transaction validation.

The block defaults to `latest`. Number/tag selectors and EIP-1898 objects share the [historical-state rules](state-history.md). `safe` and `finalized` select the current finalized head. `pending`, unknown states and pruned states return -32001 with no fallback. The simulator uses the selected header environment; it does not construct an anticipated next block.

## Bounded failures

| Limit | Maximum |
| --- | --- |
| Input account entries / accumulated distinct accounts | 1,024 |
| Input storage keys / accumulated distinct keys | 4,096 |
| Simulation passes | 8 |
| Gas per pass | 5,000,000 and selected block limit |
| Input bytecode or calldata | 128 KiB |

Input budgets count duplicates before normalization. Exceeded account/key/gas budgets and nonconvergence use -32005 rather than returning a truncated list. Invalid encoding or unsupported fields use -32602; the shared call parser also rejects byte input above 128 KiB with -32602 before simulation. The direct Rust interface reports its input-byte budget as LimitExceeded. Invalid simulation preconditions or required database errors use -32000. REVERT, out-of-gas and other EVM halts return a result with `error`; transaction prevalidation failures are JSON-RPC errors. An errored EVM run describes accesses observed up to failure and does not imply successful execution. Existing request size, concurrency and time limits also apply; these limits do not establish a whole-process memory or latency bound.

## Local validation

```sh
cargo test -p qtsos-chain --release --locked --test access_list
cargo test -p qtsos-node --all-features --release --locked --test access_list
python3 tools/verify/rpc_matrix.py --check
cargo build -p qtsos-node --no-default-features --release --locked --bin qtsos --example interop-fixture
python3 tools/verify/rpc_access_list_local.py
```

Tests cover literal London gas totals and a second execution with the returned list; storage writes; all four call opcodes; reverted children; self-destruct; coinbase and precompile rules; creation nonce overrides; historical selectors, pruning/restart; HTTP/WebSocket parity; malformed fields; input/runtime budgets; and gas-dependent nonconvergence. The executable harness uses public test keys and loopback-only chain 188868, checks restart and optional previous-executable database compatibility, and closes its processes and ports. This is local verification, not a new reference-client differential or production handover certification.
