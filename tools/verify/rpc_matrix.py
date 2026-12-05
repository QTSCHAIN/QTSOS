#!/usr/bin/env python3
"""Render/check the RPC matrix from the same catalog used by the request dispatcher."""
import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def render():
    matrix = json.loads((ROOT / "crates/node/src/rpc-compatibility.json").read_text())
    lines = [
        "# QTSOS RPC Compatibility", "",
        "Generated from `crates/node/src/rpc-compatibility.json` by `tools/verify/rpc_matrix.py`.",
        "The runtime serves this catalog through `qtsos_rpcCapabilities`. Both transports enforce its parameter counts.", "",
        "This is a method and parameter compatibility inventory, not a claim of complete Ethereum RPC support.",
        "`supported` describes the documented scope; `partial` has the restrictions shown below; `conditional` requires the documented validator configuration or experimental protocol profile.", "",
        "## State selectors", "",
        "State reads and simulations accept `latest`, `safe`, `finalized`, `earliest`, a hex block number, `{blockNumber: quantity}`, or `{blockHash: data, requireCanonical?: bool}`.",
        "The default is `latest`. All stored blocks are canonical and finalized. `safe` and `finalized` select the head.",
        "`blockNumber` and `blockHash` are mutually exclusive; `requireCanonical` is a boolean and only permitted with `blockHash`. Unknown object fields are rejected.",
        "Historical account queries, proofs and simulations require a retained post-block state. Block bodies, transaction indexes, receipts, logs and fee history do not depend on that state window.",
        matrix["pendingState"],
        "See [State history](state-history.md) for retention, pruning, configuration and rollback procedures.", "",
        "Selectors and error conventions follow [EIP-1898](https://eips.ethereum.org/EIPS/eip-1898) and [EIP-1474](https://eips.ethereum.org/EIPS/eip-1474) within the documented subset.", "",
        "## Methods", "",
        "| Method | Status | Transport | Params (min..max) | Parameters | Scope and restrictions |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for method in matrix["methods"]:
        escape = lambda value: str(value).replace("|", "\\|").replace("\n", " ")
        row = ["`" + method["method"] + "`", method["status"], ", ".join(method["transports"]) or "—",
               str(method["minParams"]) + ".." + str(method["maxParams"]) if method["status"] != "unsupported" else "—",
               ", ".join(method["parameters"]) or "—", method["notes"]]
        lines.append("| " + " | ".join(map(escape, row)) + " |")
    lines.extend(["", "## Errors and request limits", "", "| Code | Meaning |", "| --- | --- |"])
    for code, meaning in matrix["errors"].items():
        lines.append("| `" + code + "` | " + meaning + " |")
    lines.extend(["", "Only positional parameter arrays are accepted. Maximum batch size: 32. Notifications have no response.",
                  "`eth_subscribe` and `eth_unsubscribe` require WebSocket; on HTTP, valid subscription requests return -32601.",
                  "Unknown transactions/blocks return null for lookup methods; missing/pruned state returns -32001, never a fallback to latest.",
                  "State-unavailable errors include hex `requestedBlock`, `earliestAvailableBlock`, and `latestAvailableBlock` when a numeric height is known.",
                  "Simulation accepts only the listed call fields and at most two parameters. State overrides, block overrides, blob and authorization-list fields are rejected. Only eth_createAccessList accepts nonce/type; eth_call and eth_estimateGas still reject them.",
                  "Request byte limits are configurable with resource profiles. WebSocket connection/subscription/queue limits and timeouts are configurable separately.", ""])
    proof = matrix["proofLimits"]
    lines.extend(["## State proofs", "",
                  "`eth_getProof` returns [EIP-1186](https://eips.ethereum.org/EIPS/eip-1186) account and storage paths tied to the selected block's `stateRoot`.",
                  "A missing account or slot returns a verifiable absence path and zero values. Empty tries use empty proof arrays. Missing or corrupt required trie nodes return an error.",
                  "Maximum storage keys: " + str(proof["maxStorageKeys"]) + "; maximum aggregate raw RLP proof bytes: " + str(proof["maxRawNodeBytes"]) + ". Limits return -32005 before a response is returned.",
                  "Storage keys accept 0x-prefixed hex with 1..64 digits, including zero padding. Returned keys are 32-byte padded data; balance, nonce and storage values are quantities. Requested order and duplicate slots are preserved.",
                  "Proofs authenticate against a trusted block state root; they do not themselves establish that the supplied block is canonical or finalized.", ""])
    access = matrix["accessListLimits"]
    lines.extend(["## Access list generation", "",
                  "`eth_createAccessList` simulates at a retained state and discovers account/storage accesses through opcode callbacks, including reverted nested calls. Sender, top-level recipient/created address and active precompiles are excluded unless storage is accessed.",
                  "The input list is normalized and merged. Each pass uses fresh disposable state. gasUsed comes from the execution using exactly the returned list; a list does not guarantee lower gas. EVM revert/halt is represented in result.error; malformed, unavailable-state and resource errors are JSON-RPC errors.",
                  "Limits: " + str(access["maxAccounts"]) + " accounts; " + str(access["maxStorageKeys"]) + " storage keys; " + str(access["maxIterations"]) + " passes; " + str(access["maxGas"]) + " gas per pass; " + str(access["maxInputBytes"]) + " input bytes. Nonconvergence returns -32005, never an incomplete success.",
                  "See [Access list semantics and validation](rpc-access-list.md) for nonce, fee, historical state and failure behavior.", ""])
    limits = matrix["filterDefaults"]
    lines.extend(["## Polling filters", "",
                  "Six polling-filter methods are available on HTTP and WebSocket. IDs are random node-scoped handles; they are not persisted. Install notifications allocate no filter.",
                  "Changes start after installation. Explicit from/to bounds restrict new log matching; historical recovery uses getFilterLogs or bounded eth_getLogs queries.",
                  "Successful ID lookup refreshes idle expiry; querying all logs does not drain changes. Failed result/scan/overrun queries never advance the cursor.",
                  "Default limits: " + str(limits["maxFilters"]) + " filters; " + str(limits["idleTimeoutMillis"] // 1000) + " seconds idle; " + str(limits["pendingEvents"]) + " pending admission events; " + str(limits["maxResultBytes"]) + " result bytes and raw receipt bytes per scanned block.",
                  "Fixed limits: " + str(limits["maxCriteriaBytes"]) + " criteria bytes; " + str(limits["maxQueryBlocks"]) + " blocks per scan; " + str(limits["maxResults"]) + " results. Unknown/expired IDs use -32000; resource limits and pending-history overrun use -32005.",
                  "See [Polling filter lifecycle and recovery](rpc-filters.md) for configuration, semantics and local tests.", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    output = ROOT / "docs/rpc-compatibility.md"
    expected = render()
    if args.check:
        if output.read_text() != expected:
            raise SystemExit("RPC matrix is stale; run tools/verify/rpc_matrix.py")
        print("PASS RPC matrix matches runtime catalog")
    else:
        output.write_text(expected)
