# Polling Filters

QTSOS implements the six polling-filter methods listed in the [RPC compatibility matrix](rpc-compatibility.md), on HTTP and WebSocket:

| Method | Parameters | Result |
| --- | --- | --- |
| `eth_newFilter` | log criteria | random filter ID |
| `eth_newBlockFilter` | none | random filter ID |
| `eth_newPendingTransactionFilter` | none | random filter ID |
| `eth_getFilterChanges` | filter ID | new logs or hashes, advancing the cursor on success |
| `eth_getFilterLogs` | log filter ID | logs matching the original criteria, without advancing the cursor |
| `eth_uninstallFilter` | filter ID | true when removed; false for an unknown/expired ID |

These interfaces use the [Ethereum execution API filter method shapes](https://github.com/ethereum/execution-apis/blob/main/src/eth/filter.yaml) within the scope documented here. They do not enable full Ethereum RPC support.

## Lifecycle and ordering

IDs are random 128-bit node-scoped handles encoded as hex quantities. HTTP and WebSocket requests to the same node share them; closing a WebSocket does not uninstall a polling filter. Route subsequent polls to the same node, including behind a load balancer. Knowledge of an ID permits polling and uninstalling it.

Filters live in memory. They expire after the configured idle interval, and all IDs become invalid when the node restarts. Lookup of a live ID refreshes its idle timer, including a resource-limited poll. Missing or expired filters return -32000. Uninstalling one returns false. Creation notifications without a request ID allocate no filter.

Installation, transaction admission, block import and cursor updates share the chain/pool lock. A changes query begins after installation. Block filters return subsequently committed canonical hashes in height order. They read durable blocks, so delivery does not depend on a transient event channel retaining every block notification.

Pending filters report hashes newly admitted to the local transaction pool, including queued entries. Duplicate submissions do not create another admission event. They do not replay transactions already present at installation, nor restore old events from the persistent pool after a restart. The full-transaction option is not implemented.

## Log matching and historical reads

`eth_newFilter` accepts `fromBlock`, `toBlock`, `address` and `topics`. Addresses can be a single address or an array. Topics support position matching, null wildcards and OR arrays through the existing log matcher. Unknown fields, `blockHash`, and pending log bounds are rejected. Use `eth_getLogs` for a one-shot block-hash query.

Changes contain only new committed logs after installation. Specifying an older `fromBlock` restricts matching but does not replay previous logs. Numeric future bounds can be installed; changes return only matching blocks that have actually arrived. Bounds expressed as latest/safe/finalized use the finalized head. The lower bound for live delivery is resolved at installation, so multiple blocks between polls are not skipped.

`eth_getFilterLogs` evaluates the original criteria against the current head. It does not consume changes. Omitted bounds behave as latest, so a default filter's full-log query selects the current head; use an explicit `fromBlock` such as earliest or a checkpoint number for a wider historical query. Future or reversed ranges return -32602. All stored block/receipt data remain queryable independently of historical-state pruning, within query limits.

The finalized chain does not produce synthetic removed-log or rollback notifications. Returned committed logs have `removed: false`.

## Resource limits and recovery

| Setting | Default | Allowed values |
| --- | --- | --- |
| `--rpc-max-filters` | 1024 | 1..4096 |
| `--rpc-filter-timeout-seconds` | 300 | 1..3600 |
| `--rpc-filter-pending-events` | 8192 | 1..65536 |
| `--rpc-filter-result-bytes` | 4194304 | 1024..8388608 |

These are startup resource settings. Active filter counts and effective limits are returned by `qtsos_status.rpcFilters`; capabilities and the matrix describe defaults. Criteria are limited to 16384 encoded bytes. Each query scans at most 2048 blocks and returns at most 4096 items. The configured result-byte budget also bounds raw receipts decoded per scanned block. These budgets do not define a process-wide memory or latency guarantee.

The pending event ring is shared and bounded. If it has overwritten an unread admission, polling returns -32005. A query that exceeds its scan, result count or byte budget also returns -32005. Failure leaves the cursor unchanged; repeated polling does not silently discard an unread suffix. The node does not wait for slow pollers during admission or consensus.

On expiry, restart or overrun, create a new filter and reconcile missed data. Applications should persist their last processed block number/hash, query bounded historical block/log ranges, and deduplicate by block hash, transaction hash and log index. Pending event loss requires reconciling pool contents, transaction hashes, receipts and account nonces; a block cursor alone cannot recover still-unmined pool admissions. A log query that exceeds the per-block receipt budget can be recovered through suitably bounded and selective `eth_getLogs` queries, subject to that method's own limits.

## Local verification

```sh
cargo test -p qtsos-node --release --locked --test filters
cargo test -p qtsos-node --release --locked --lib server::filters
python3 tools/verify/rpc_matrix.py --check
cargo build -p qtsos-node --release --locked --bin qtsos --example interop-fixture
python3 tools/verify/rpc_filters_local.py
```

Tests cover pending order/deduplication, expiry refresh, quota release, notification handling, explicit overrun, result/criteria limits, wrong-type and unknown IDs, no cursor advancement on failure, historical/full-query semantics, and restart. Local P2P imports drive actual log/block delivery and are compared with committed receipts and historical RPC. HTTP and WebSocket share filter handles. The executable script uses isolated chain 188868 and public test keys, checks previous-client database compatibility when supplied, and stops its owned processes and ports. No production-chain validation is implied.
