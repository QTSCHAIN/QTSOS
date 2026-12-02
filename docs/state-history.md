# Bounded Historical State

QTSOS can retain a configurable window of canonical post-block states. The window counts states including the current finalized head; it does not change chain rules, genesis, block hashes, validator membership or signing journals.

The default is **1 state**, preserving latest-only storage. Historical block bodies and receipts remain available independently. This feature is not archive mode, snapshot synchronization or recovery of already pruned states.

## Configure and inspect

For a stopped, initialized node:

```sh
qtsos state-history --genesis /path/to/genesis.json --chain-dir /path/to/chain
qtsos state-history --genesis /path/to/genesis.json --chain-dir /path/to/chain --window 256
```

At startup:

```sh
qtsos run --genesis /path/to/genesis.json --chain-dir /path/to/chain \
  --node-dir /path/to/node --history-state-window 256
```

The window must be 1..100000. Omitting the flag preserves the stored setting, including across restarts. A new database starts with one state. The policy is committed synchronously to the database; each block atomically commits its updated retention boundary alongside state, receipts and validator checkpoint.

The CLI requires the exclusive database lock and cannot configure a running node. RPC provides read-only inspection:

```json
{"jsonrpc":"2.0","id":1,"method":"qtsos_stateHistory","params":[]}
```

The response includes `windowBlocks`, `earliestAvailableBlock`, `latestAvailableBlock`, `availableStates`, `storageVersion` and `legacyClientCompatible`. These extension fields are decimal numbers. Standard RPC block selectors and quantities remain hex strings.

Enabling a window on an existing latest-only database starts availability at its current head. Future imports accumulate states up to the configured count. Shrinking moves the boundary forward immediately; enlarging it cannot move the boundary backward, even if some discarded trie nodes still happen to exist on disk. No state is advertised on the basis of accidental disk leftovers.

## Query a retained state

```sh
qtsos account --genesis /path/to/genesis.json --chain-dir /path/to/chain \
  --address 0x0000000000000000000000000000000000000070 --block 120
qtsos storage --genesis /path/to/genesis.json --chain-dir /path/to/chain \
  --address 0x0000000000000000000000000000000000000070 --slot 0x0 --block 120
```

`eth_getBalance`, `eth_getTransactionCount`, `eth_getCode`, `eth_getStorageAt`, `eth_call`, `eth_estimateGas` and `eth_getProof` use the selected retained state. Simulation also uses that block's execution environment, including number, timestamp, gas limit, base fee, beneficiary and difficulty. `BLOCKHASH` resolves relative to the selected block's London execution context. Simulation never commits state changes.

```json
{"jsonrpc":"2.0","id":1,"method":"eth_getBalance","params":["0x0000000000000000000000000000000000000070",{"blockNumber":"0x78"}]}
```

EIP-1898 block-hash selectors are supported. Unavailable states return -32001 with the retained bounds; future blocks, unmaterialized pending state and unknown hashes are also explicit errors. `pending` transaction count retains its transaction-pool behavior. See the [RPC compatibility matrix](rpc-compatibility.md) for parameter and transport limits.

## Pruning and resource use

```sh
qtsos prune-state --genesis /path/to/genesis.json --chain-dir /path/to/chain
```

Pruning validates and marks the union of all retained account tries and storage tries, and checks their contract code, before deleting unreachable trie nodes. A missing node, corrupted trie or mark-budget failure aborts before sweeping. The current implementation retains at most 2,000,000 distinct trie nodes in the mark set per pruning pass; large state sets can exceed this limit even with a small state window. A failed mark pass leaves state untouched and requires operational intervention to reduce the workload or improve the pruner.

The runtime's existing `--prune-state` option runs pruning on startup and after each additional 100000 imported blocks; it now respects the retained window. A smaller window changes availability immediately but does not itself reclaim disk space. Run pruning explicitly while stopped when disk reclamation is needed. Code blobs and address/slot preimages are retained. Window size bounds the number of advertised states, not total database bytes or pruning duration. Block/receipt growth is unchanged.

## Local database compatibility and rollback

Default one-state databases retain **QTSOS_CHAIN v2**. A window greater than one explicitly enables **v3**, storing its policy in the same metadata checkpoint. Earlier binaries reject v3 before opening it for writing; this prevents their head-only pruning from deleting promised historical state.

`legacyClientCompatible` refers to earlier clients that support QTSOS_CHAIN v2; it does not imply compatibility with pre-v2 releases.

To return to an older v2-compatible binary:

1. Stop the current validator and preserve its database and signing authority/journal together.
2. With the current binary, run `state-history ... --window 1`. This synchronously returns the local metadata to v2 and relinquishes historical-state availability.
3. Inspect the current head and run `audit`. Restart the older binary on the same current database and signing journal using the existing controlled signer handover procedure.

No block/state rollback or signing-journal reset is part of this conversion. Do not run two validator instances with the same signing authority. The local format change does not alter P2P compatibility with existing peers.

## Validation boundary

Tests cover local synthetic chains, contract state changes, selected-block simulation, epoch crossing, configuration persistence, pruning, JSON-RPC errors, WebSocket reads and cross-version rollback. They do not establish production full-history synchronization, archive completeness, performance benchmarks or independent security assurance.
