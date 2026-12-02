# Block Receipts, Transaction Indices and State Proofs

These read APIs are served on HTTP and WebSocket. Their parameter counts and restrictions are part of the [runtime RPC matrix](rpc-compatibility.md).

## Block data

- `eth_getBlockReceipts(block)` returns every receipt in canonical transaction order, including status, cumulative gas, per-transaction gas, contract address and globally ordered log indices. It accepts number/tag, raw block hash and EIP-1898 objects. An empty block returns `[]`; an unknown block returns `null`.
- `eth_getTransactionByBlockNumberAndIndex(block, index)` and `eth_getTransactionByBlockHashAndIndex(hash, index)` return the same transaction object as `eth_getTransactionByHash`, including block context and the London envelope fields. Indices are hex quantities. Unknown blocks and out-of-range indices return `null`.

These methods read stored blocks and receipts independently of the state window. `pending` blocks are not materialized and return -32001. Receipt formatting preserves the existing compatibility behavior of reporting the attempted CREATE address on failed creation; check `status` and code to determine successful deployment.

Examples:

```json
{"jsonrpc":"2.0","id":1,"method":"eth_getBlockReceipts","params":["0x10"]}
{"jsonrpc":"2.0","id":2,"method":"eth_getTransactionByBlockNumberAndIndex","params":["0x10","0x0"]}
```

## State proofs

`eth_getProof(address, storageKeys, block?)` follows the [EIP-1186 account/storage proof format](https://eips.ethereum.org/EIPS/eip-1186). The block defaults to latest and supports the same number, tag and EIP-1898 object selectors as other state queries. A retained post-block state is required; see [State history](state-history.md).

```json
{"jsonrpc":"2.0","id":3,"method":"eth_getProof","params":["0x0000000000000000000000000000000000000070",["0x0","0x01"],{"blockNumber":"0x10"}]}
```

The result contains `address`, `balance`, `nonce`, `codeHash`, `storageHash`, `accountProof`, and `storageProof`. Proof entries are raw RLP trie nodes encoded as hex data. Account paths use Keccak-256(address); storage paths use Keccak-256(the 32-byte storage key). The account leaf authenticates its storage root, which anchors each requested storage proof.

Nonexistent accounts and slots return zero values with a verifiable absence path. Absent accounts report zero balance/nonce, the empty code hash and the empty storage root; the account path establishes absence. For an empty trie, the empty root and an empty proof array establish absence. Missing or corrupt nodes required for a requested path are errors, rather than evidence of an absent value. An account-only request with no storage keys does not require opening its storage trie.

Storage inputs accept `0x` followed by 1..64 hex digits, including padded data and short quantities. Output keys are always padded to 32 bytes, within the [execution API storage-proof schema](https://github.com/ethereum/execution-apis/blob/main/src/schemas/state.yaml). The order and multiplicity of requested slots are preserved. Balance, nonce and values use quantity encoding.

Each call allows at most 256 storage keys and 4 MiB of aggregate raw RLP proof nodes, counting repeated paths as returned. Limit errors use -32005; malformed parameters use -32602; an unknown or unavailable/pruned state uses -32001; required database corruption uses -32000. No database format, chain rules or validator signing state changes are required by these APIs.

A proof must be checked against a trusted block state root. It authenticates data under that root; it does not independently authenticate the block's consensus certificate or finality.

## Local verification

```sh
cargo test -p qtsos-chain --release --locked --test proof
cargo test -p qtsos-node --release --locked --test proof_rpc
python3 tools/verify/rpc_matrix.py --check
cargo build -p qtsos-node --release --locked --bin qtsos --example interop-fixture
python3 tools/verify/rpc_proof_local.py
```

The chain and RPC tests use a separate MPT path verifier, without the generator's `get_proof` or `verify_proof` implementation. They verify membership, absence, tampering, wrong roots, empty tries, inline/extension paths, historical states, pruning and restart. RPC checks also compare all three London transaction envelopes, successful and reverted execution, creation, aggregate receipts and log indices, invalid inputs, and HTTP/WebSocket responses.

The executable acceptance script uses generated public test keys on isolated chain 188868, permits only loopback peers, and closes its owned processes and ports. It checks RPC agreement, pruning/restart and optional previous-client database compatibility; cryptographic proof verification is covered by the separate Rust tests. These results are local validation, not production-chain or independent security certification.
