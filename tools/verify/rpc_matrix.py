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
        "`supported` describes the documented scope; `partial` has the restrictions shown below; `conditional` requires explicit validator configuration.", "",
        "## State selectors", "",
        "State reads and simulations accept `latest`, `safe`, `finalized`, `earliest`, a hex block number, `{blockNumber: quantity}`, or `{blockHash: data, requireCanonical?: bool}`.",
        "The default is `latest`. All stored blocks are canonical and finalized. `safe` and `finalized` select the head.",
        "`blockNumber` and `blockHash` are mutually exclusive; `requireCanonical` is a boolean and only permitted with `blockHash`. Unknown object fields are rejected.",
        "Historical account queries and simulations require a retained post-block state. Block bodies, transaction indexes, receipts, logs and fee history do not depend on that state window.",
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
                  "Simulation accepts only the listed call fields and at most two parameters. State overrides, block overrides, nonce/type fields, blob and authorization-list fields are rejected.",
                  "Request byte limits are configurable with resource profiles. WebSocket connection/subscription/queue limits and timeouts are configurable separately.", ""])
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
