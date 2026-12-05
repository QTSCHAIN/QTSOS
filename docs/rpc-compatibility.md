# QTSOS RPC Compatibility

Generated from `crates/node/src/rpc-compatibility.json` by `tools/verify/rpc_matrix.py`.
The runtime serves this catalog through `qtsos_rpcCapabilities`. Both transports enforce its parameter counts.

This is a method and parameter compatibility inventory, not a claim of complete Ethereum RPC support.
`supported` describes the documented scope; `partial` has the restrictions shown below; `conditional` requires the documented validator configuration or experimental protocol profile.

## State selectors

State reads and simulations accept `latest`, `safe`, `finalized`, `earliest`, a hex block number, `{blockNumber: quantity}`, or `{blockHash: data, requireCanonical?: bool}`.
The default is `latest`. All stored blocks are canonical and finalized. `safe` and `finalized` select the head.
`blockNumber` and `blockHash` are mutually exclusive; `requireCanonical` is a boolean and only permitted with `blockHash`. Unknown object fields are rejected.
Historical account queries, proofs and simulations require a retained post-block state. Block bodies, transaction indexes, receipts, logs and fee history do not depend on that state window.
Only transaction count uses pool state; feeHistory pending aliases latest. Other pending state/block requests return -32001.
See [State history](state-history.md) for retention, pruning, configuration and rollback procedures.

Selectors and error conventions follow [EIP-1898](https://eips.ethereum.org/EIPS/eip-1898) and [EIP-1474](https://eips.ethereum.org/EIPS/eip-1474) within the documented subset.

## Methods

| Method | Status | Transport | Params (min..max) | Parameters | Scope and restrictions |
| --- | --- | --- | --- | --- | --- |
| `admin_peers` | unsupported | — | — | — | Not implemented; returns -32601. |
| `debug_traceCall` | unsupported | — | — | — | Not implemented; returns -32601. |
| `debug_traceTransaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_accounts` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_blockNumber` | supported | http, websocket | 0..0 | — | Current canonical finalized height. |
| `eth_call` | partial | http, websocket | 1..2 | call object, block? | Retained London state and selected block environment; maximum 5,000,000 gas and 128 KiB input; no state/block overrides; pending unavailable. Allowed call fields: from,to,value,data,input,gas,gasPrice,maxFeePerGas,maxPriorityFeePerGas,chainId,accessList. |
| `eth_chainId` | supported | http, websocket | 0..0 | — | Configured EVM chain ID as a quantity. |
| `eth_createAccessList` | partial | http, websocket | 1..2 | call object (optional nonce/type), block? | London opcode access discovery at retained state, with bounded fixed-point simulation. Sender/recipient/precompiles excluded unless storage is touched; seeds normalized and merged. gasUsed uses the returned list; EVM failure is returned in result.error. Explicit nonce uses a disposable overlay; valid type is ignored. No state/block overrides or pending state. Limits: 1024 account entries, 4096 keys, 8 passes, 5M gas, 128 KiB input. |
| `eth_estimateGas` | partial | http, websocket | 1..2 | call object, block? | Retained London state and selected block environment; maximum 5,000,000 gas and 128 KiB input; no state/block overrides; pending unavailable. Allowed call fields: from,to,value,data,input,gas,gasPrice,maxFeePerGas,maxPriorityFeePerGas,chainId,accessList. |
| `eth_feeHistory` | partial | http, websocket | 2..3 | count quantity, newest block/tag, reward percentiles? | 1..128 blocks; at most 20 sorted percentiles; pending aliases latest. |
| `eth_gasPrice` | supported | http, websocket | 0..0 | — | Head base fee plus the local 1 Gwei priority-fee suggestion. |
| `eth_getBalance` | partial | http, websocket | 1..2 | address, block? | Default latest; retained post-block state only; EIP-1898 supported. |
| `eth_getBlockByHash` | partial | http, websocket | 2..2 | block hash, fullTransactions bool | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getBlockByNumber` | partial | http, websocket | 2..2 | block number/tag, fullTransactions bool | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getBlockReceipts` | partial | http, websocket | 1..1 | block number/tag, raw hash, or EIP-1898 object | Canonical London receipts in transaction order; unknown block returns null; genesis/empty blocks return []; pending unavailable. Independent of the state window. |
| `eth_getBlockTransactionCountByHash` | partial | http, websocket | 1..1 | block hash | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getBlockTransactionCountByNumber` | partial | http, websocket | 1..1 | block number/tag | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getCode` | partial | http, websocket | 1..2 | address, block? | Default latest; retained post-block state only; EIP-1898 supported. |
| `eth_getFilterChanges` | partial | http, websocket | 1..1 | filter id | Returns and advances changes only on success. Unknown/expired ID: -32000; overrun/scan/result budget: -32005 with cursor unchanged. |
| `eth_getFilterLogs` | partial | http, websocket | 1..1 | log filter id | Evaluates original log range at current head without advancing changes. Non-log/unknown/expired filter: -32000; invalid/future range: -32602; bounded query limits apply. |
| `eth_getLogs` | partial | http, websocket | 1..1 | filter {fromBlock?, toBlock?, blockHash?, address?, topics?} | Maximum 2048 blocks and 4096 results; blockHash excludes range fields. |
| `eth_getProof` | partial | http, websocket | 2..3 | address, storage keys array, block? | EIP-1186 account/storage inclusion and absence proofs at retained state; EIP-1898 selectors; default latest. Up to 256 keys and 4 MiB raw proof nodes. Hex storage keys allow leading zeroes, 1..64 digits, and are returned as padded 32-byte data. Missing/corrupt trie nodes are errors; pending unavailable. |
| `eth_getStorageAt` | partial | http, websocket | 2..3 | address, slot quantity, block? | 32-byte result; retained state; EIP-1898 supported. |
| `eth_getTransactionByBlockHashAndIndex` | partial | http, websocket | 2..2 | block hash, transaction index quantity | Canonical transaction with block context; unknown block or out-of-range index returns null. Independent of the state window. |
| `eth_getTransactionByBlockNumberAndIndex` | partial | http, websocket | 2..2 | block number/tag, transaction index quantity | Canonical transaction with block context; unknown block or out-of-range index returns null; pending unavailable. Independent of the state window. |
| `eth_getTransactionByHash` | supported | http, websocket | 1..1 | transaction hash | Unknown returns null; pending transaction receipts return null. |
| `eth_getTransactionCount` | partial | http, websocket | 1..2 | address, block? | Retained state; pending includes executable pool nonce sequence. |
| `eth_getTransactionReceipt` | supported | http, websocket | 1..1 | transaction hash | Unknown returns null; pending transaction receipts return null. |
| `eth_maxPriorityFeePerGas` | supported | http, websocket | 0..0 | — | Local 1 Gwei priority-fee suggestion. |
| `eth_newBlockFilter` | partial | http, websocket | 0..0 | — | New canonical block hashes after installation, in ascending height order. |
| `eth_newFilter` | partial | http, websocket | 1..1 | log filter {fromBlock?,toBlock?,address?,topics?} | Live committed logs after installation; from/to restrict matching. No historical replay through changes; getFilterLogs queries original range. blockHash, pending and unknown criteria fields rejected. |
| `eth_newPendingTransactionFilter` | partial | http, websocket | 0..0 | — | New local pool-admission hashes after installation, including queued entries; duplicates are suppressed by pool admission. No full-transaction option; existing pool entries are not replayed. |
| `eth_protocolVersion` | supported | http, websocket | 0..0 | — | Native eth/68 protocol version. |
| `eth_sendRawTransaction` | partial | http, websocket | 1..1 | signed transaction data | London legacy/type-1/type-2 only; pool admission is not finalization. |
| `eth_sendTransaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_sign` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_signTransaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_subscribe` | partial | websocket | 1..2 | newHeads \| logs \| newPendingTransactions, logs filter? | Connection-scoped, live only; pending emits hashes; no full-transaction subscription. Slow connections are closed. |
| `eth_syncing` | supported | http, websocket | 0..0 | — | False at the observed peer head; otherwise synchronization heights. This does not establish production-history completeness. |
| `eth_uninstallFilter` | partial | http, websocket | 1..1 | filter id | Removes the node-scoped filter; false for unknown or expired IDs. IDs are shared by HTTP/WebSocket and invalid after node restart. |
| `eth_unsubscribe` | supported | websocket | 1..1 | subscription id | Only affects subscriptions on this WebSocket. |
| `net_listening` | supported | http, websocket | 0..0 | — | True while the RPC node is running. |
| `net_peerCount` | supported | http, websocket | 0..0 | — | Current connected peer count as a quantity. |
| `net_version` | supported | http, websocket | 0..0 | — | Configured network ID as a decimal string. |
| `personal_unlockAccount` | unsupported | — | — | — | Not implemented; returns -32601. |
| `qbft_discardValidatorVote` | conditional | http, websocket | 1..1 | validator address | Requires configured active validator and opt-in loopback vote administration. |
| `qbft_getPendingVotes` | conditional | http, websocket | 0..0 | — | Requires configured active validator and opt-in loopback vote administration. |
| `qbft_getValidatorsByBlockHash` | supported | http, websocket | 1..1 | block number/tag or hash | Compatibility method names; pending number queries next-block validators. |
| `qbft_getValidatorsByBlockNumber` | supported | http, websocket | 1..1 | block number/tag or hash | Compatibility method names; pending number queries next-block validators. |
| `qbft_proposeValidatorVote` | conditional | http, websocket | 2..2 | validator address, add bool | Requires configured active validator and opt-in loopback vote administration. |
| `qtsos_getBlockSigners` | supported | http, websocket | 1..1 | block number/tag | Canonical commit certificate signers. |
| `qtsos_getHybridState` | conditional | http, websocket | 0..1 | signer? | Experimental hybrid profile only. Returns the head-bound registry root and policy, optionally the key effective at the next height. This is a registry summary, not an EVM trie membership proof; no historical selector. |
| `qtsos_health` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `qtsos_preflight` | supported | http, websocket | 1..1 | preflight request object | QTSOS takeover checks; see operations guide. |
| `qtsos_rpcCapabilities` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `qtsos_sendHybridTransaction` | conditional | http, websocket | 1..1 | canonical QTSHA001 hex envelope | Experimental loopback-only hybrid genesis profile. Verifies original transaction and PQ witness at the next block, persists both in the pool, returns the unchanged Ethereum transaction hash. Raw witness gossip is not implemented; committed header witnesses synchronize with blocks. Pool admission is not finalization. |
| `qtsos_stateHistory` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `qtsos_status` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `rpc_modules` | supported | http, websocket | 0..0 | — | Supported RPC namespace versions, including legacy consensus namespace names for compatibility. |
| `trace_transaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `txpool_content` | supported | http, websocket | 0..0 | — | Revalidated pending/queued transactions grouped by sender and nonce. |
| `txpool_status` | supported | http, websocket | 0..0 | — | Revalidated pending and queued transaction counts. |
| `web3_clientVersion` | supported | http, websocket | 0..0 | — | QTSOS client/version string. |
| `web3_sha3` | supported | http, websocket | 1..1 | data | Keccak-256; at most 1 MiB input. |

## Errors and request limits

| Code | Meaning |
| --- | --- |
| `-32700` | parse error |
| `-32600` | invalid request or batch |
| `-32601` | method not found or transport unavailable |
| `-32602` | invalid params, extra params, unsupported call fields or overrides |
| `-32000` | validation/database failure |
| `-32001` | block/state unavailable, outside retained window, or unmaterialized pending state |
| `-32004` | vote administration unavailable |
| `-32005` | resource limit exceeded |
| `3` | EVM revert or halt |

Only positional parameter arrays are accepted. Maximum batch size: 32. Notifications have no response.
`eth_subscribe` and `eth_unsubscribe` require WebSocket; on HTTP, valid subscription requests return -32601.
Unknown transactions/blocks return null for lookup methods; missing/pruned state returns -32001, never a fallback to latest.
State-unavailable errors include hex `requestedBlock`, `earliestAvailableBlock`, and `latestAvailableBlock` when a numeric height is known.
Simulation accepts only the listed call fields and at most two parameters. State overrides, block overrides, blob and authorization-list fields are rejected. Only eth_createAccessList accepts nonce/type; eth_call and eth_estimateGas still reject them.
Request byte limits are configurable with resource profiles. WebSocket connection/subscription/queue limits and timeouts are configurable separately.

## State proofs

`eth_getProof` returns [EIP-1186](https://eips.ethereum.org/EIPS/eip-1186) account and storage paths tied to the selected block's `stateRoot`.
A missing account or slot returns a verifiable absence path and zero values. Empty tries use empty proof arrays. Missing or corrupt required trie nodes return an error.
Maximum storage keys: 256; maximum aggregate raw RLP proof bytes: 4194304. Limits return -32005 before a response is returned.
Storage keys accept 0x-prefixed hex with 1..64 digits, including zero padding. Returned keys are 32-byte padded data; balance, nonce and storage values are quantities. Requested order and duplicate slots are preserved.
Proofs authenticate against a trusted block state root; they do not themselves establish that the supplied block is canonical or finalized.

## Access list generation

`eth_createAccessList` simulates at a retained state and discovers account/storage accesses through opcode callbacks, including reverted nested calls. Sender, top-level recipient/created address and active precompiles are excluded unless storage is accessed.
The input list is normalized and merged. Each pass uses fresh disposable state. gasUsed comes from the execution using exactly the returned list; a list does not guarantee lower gas. EVM revert/halt is represented in result.error; malformed, unavailable-state and resource errors are JSON-RPC errors.
Limits: 1024 accounts; 4096 storage keys; 8 passes; 5000000 gas per pass; 131072 input bytes. Nonconvergence returns -32005, never an incomplete success.
See [Access list semantics and validation](rpc-access-list.md) for nonce, fee, historical state and failure behavior.

## Polling filters

Six polling-filter methods are available on HTTP and WebSocket. IDs are random node-scoped handles; they are not persisted. Install notifications allocate no filter.
Changes start after installation. Explicit from/to bounds restrict new log matching; historical recovery uses getFilterLogs or bounded eth_getLogs queries.
Successful ID lookup refreshes idle expiry; querying all logs does not drain changes. Failed result/scan/overrun queries never advance the cursor.
Default limits: 1024 filters; 300 seconds idle; 8192 pending admission events; 4194304 result bytes and raw receipt bytes per scanned block.
Fixed limits: 16384 criteria bytes; 2048 blocks per scan; 4096 results. Unknown/expired IDs use -32000; resource limits and pending-history overrun use -32005.
See [Polling filter lifecycle and recovery](rpc-filters.md) for configuration, semantics and local tests.
