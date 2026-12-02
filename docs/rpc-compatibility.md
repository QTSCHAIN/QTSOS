# QTSOS RPC Compatibility

Generated from `crates/node/src/rpc-compatibility.json` by `tools/verify/rpc_matrix.py`.
The runtime serves this catalog through `qtsos_rpcCapabilities`. Both transports enforce its parameter counts.

This is a method and parameter compatibility inventory, not a claim of complete Ethereum RPC support.
`supported` describes the documented scope; `partial` has the restrictions shown below; `conditional` requires explicit validator configuration.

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
| `eth_blockNumber` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_call` | partial | http, websocket | 1..2 | call object, block? | Retained London state and selected block environment; maximum 5,000,000 gas and 128 KiB input; no state/block overrides; pending unavailable. Allowed call fields: from,to,value,data,input,gas,gasPrice,maxFeePerGas,maxPriorityFeePerGas,chainId,accessList. |
| `eth_chainId` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_createAccessList` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_estimateGas` | partial | http, websocket | 1..2 | call object, block? | Retained London state and selected block environment; maximum 5,000,000 gas and 128 KiB input; no state/block overrides; pending unavailable. Allowed call fields: from,to,value,data,input,gas,gasPrice,maxFeePerGas,maxPriorityFeePerGas,chainId,accessList. |
| `eth_feeHistory` | partial | http, websocket | 2..3 | count quantity, newest block/tag, reward percentiles? | 1..128 blocks; at most 20 sorted percentiles; pending aliases latest. |
| `eth_gasPrice` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_getBalance` | partial | http, websocket | 1..2 | address, block? | Default latest; retained post-block state only; EIP-1898 supported. |
| `eth_getBlockByHash` | partial | http, websocket | 2..2 | block number/tag or hash, fullTransactions bool | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getBlockByNumber` | partial | http, websocket | 2..2 | block number/tag or hash, fullTransactions bool | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getBlockReceipts` | partial | http, websocket | 1..1 | block number/tag, raw hash, or EIP-1898 object | Canonical London receipts in transaction order; unknown block returns null; genesis/empty blocks return []; pending unavailable. Independent of the state window. |
| `eth_getBlockTransactionCountByHash` | partial | http, websocket | 1..1 | block number/tag or hash | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getBlockTransactionCountByNumber` | partial | http, websocket | 1..1 | block number/tag or hash | All canonical finalized blocks; unknown returns null; pending unavailable. |
| `eth_getCode` | partial | http, websocket | 1..2 | address, block? | Default latest; retained post-block state only; EIP-1898 supported. |
| `eth_getFilterChanges` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_getFilterLogs` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_getLogs` | partial | http, websocket | 1..1 | filter {fromBlock?, toBlock?, blockHash?, address?, topics?} | Maximum 2048 blocks and 4096 results; blockHash excludes range fields. |
| `eth_getProof` | partial | http, websocket | 2..3 | address, storage keys array, block? | EIP-1186 account/storage inclusion and absence proofs at retained state; EIP-1898 selectors; default latest. Up to 256 keys and 4 MiB raw proof nodes. Hex storage keys allow leading zeroes, 1..64 digits, and are returned as padded 32-byte data. Missing/corrupt trie nodes are errors; pending unavailable. |
| `eth_getStorageAt` | partial | http, websocket | 2..3 | address, slot quantity, block? | 32-byte result; retained state; EIP-1898 supported. |
| `eth_getTransactionByBlockHashAndIndex` | partial | http, websocket | 2..2 | block hash, transaction index quantity | Canonical transaction with block context; unknown block or out-of-range index returns null. Independent of the state window. |
| `eth_getTransactionByBlockNumberAndIndex` | partial | http, websocket | 2..2 | block number/tag, transaction index quantity | Canonical transaction with block context; unknown block or out-of-range index returns null; pending unavailable. Independent of the state window. |
| `eth_getTransactionByHash` | supported | http, websocket | 1..1 | transaction hash | Unknown returns null; pending transaction receipts return null. |
| `eth_getTransactionCount` | partial | http, websocket | 1..2 | address, block? | Retained state; pending includes executable pool nonce sequence. |
| `eth_getTransactionReceipt` | supported | http, websocket | 1..1 | transaction hash | Unknown returns null; pending transaction receipts return null. |
| `eth_maxPriorityFeePerGas` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_newBlockFilter` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_newFilter` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_newPendingTransactionFilter` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_protocolVersion` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_sendRawTransaction` | partial | http, websocket | 1..1 | signed transaction data | London legacy/type-1/type-2 only; pool admission is not finalization. |
| `eth_sendTransaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_sign` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_signTransaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_subscribe` | partial | websocket | 1..2 | newHeads \| logs \| newPendingTransactions, logs filter? | Connection-scoped, live only; pending emits hashes; no full-transaction subscription. Slow connections are closed. |
| `eth_syncing` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `eth_uninstallFilter` | unsupported | — | — | — | Not implemented; returns -32601. |
| `eth_unsubscribe` | supported | websocket | 1..1 | subscription id | Only affects subscriptions on this WebSocket. |
| `net_listening` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `net_peerCount` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `net_version` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `personal_unlockAccount` | unsupported | — | — | — | Not implemented; returns -32601. |
| `qbft_discardValidatorVote` | conditional | http, websocket | 1..1 | validator address | Requires configured active validator and opt-in loopback vote administration. |
| `qbft_getPendingVotes` | conditional | http, websocket | 0..0 | — | Requires configured active validator and opt-in loopback vote administration. |
| `qbft_getValidatorsByBlockHash` | supported | http, websocket | 1..1 | block number/tag or hash | Compatibility method names; pending number queries next-block validators. |
| `qbft_getValidatorsByBlockNumber` | supported | http, websocket | 1..1 | block number/tag or hash | Compatibility method names; pending number queries next-block validators. |
| `qbft_proposeValidatorVote` | conditional | http, websocket | 2..2 | validator address, add bool | Requires configured active validator and opt-in loopback vote administration. |
| `qtsos_getBlockSigners` | supported | http, websocket | 1..1 | block number/tag | Canonical commit certificate signers. |
| `qtsos_health` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `qtsos_preflight` | supported | http, websocket | 1..1 | preflight request object | QTSOS takeover checks; see operations guide. |
| `qtsos_rpcCapabilities` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `qtsos_stateHistory` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `qtsos_status` | supported | http, websocket | 0..0 | — | QTSOS extension; state history policy is read-only through RPC. |
| `rpc_modules` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `trace_transaction` | unsupported | — | — | — | Not implemented; returns -32601. |
| `txpool_content` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `txpool_status` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
| `web3_clientVersion` | supported | http, websocket | 0..0 | — | eth_accounts returns []; local keys are not exposed by RPC. |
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
Simulation accepts only the listed call fields and at most two parameters. State overrides, block overrides, nonce/type fields, blob and authorization-list fields are rejected.
Request byte limits are configurable with resource profiles. WebSocket connection/subscription/queue limits and timeouts are configurable separately.

## State proofs

`eth_getProof` returns [EIP-1186](https://eips.ethereum.org/EIPS/eip-1186) account and storage paths tied to the selected block's `stateRoot`.
A missing account or slot returns a verifiable absence path and zero values. Empty tries use empty proof arrays. Missing or corrupt required trie nodes return an error.
Maximum storage keys: 256; maximum aggregate raw RLP proof bytes: 4194304. Limits return -32005 before a response is returned.
Storage keys accept 0x-prefixed hex with 1..64 digits, including zero padding. Returned keys are 32-byte padded data; balance, nonce and storage values are quantities. Requested order and duplicate slots are preserved.
Proofs authenticate against a trusted block state root; they do not themselves establish that the supplied block is canonical or finalized.
