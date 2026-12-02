#!/usr/bin/env python3
"""Check an isolated chain 188868. Optional test transactions are loopback-only."""
import argparse
import ipaddress
import json
from pathlib import Path
import time
import urllib.parse
import urllib.request


def rpc(url, method, params=None):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or []}).encode()
    request = urllib.request.Request(url, data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=5) as response:
        result = json.load(response)
    if "error" in result:
        raise RuntimeError(f"{method}: {result['error']}")
    return result["result"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--besu", required=True)
    parser.add_argument("--qtsos", required=True)
    parser.add_argument("--reader")
    parser.add_argument("--test-root", type=Path, required=True)
    parser.add_argument("--send-test-transactions", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    urls = [args.besu, args.qtsos] + ([args.reader] if args.reader else [])
    for url in urls:
        host = urllib.parse.urlparse(url).hostname
        if host != "localhost" and not ipaddress.ip_address(host).is_loopback:
            raise RuntimeError("This test tool accepts loopback test nodes only")
        if int(rpc(url, "eth_chainId"), 16) != 188868:
            raise RuntimeError("Refusing to use any chain other than isolated test chain 188868")
    public = json.loads((args.test_root / "public.json").read_text())
    if public.get("testOnly") is not True:
        raise RuntimeError("Expected generated test-only fixture directory")
    hashes = []
    files = sorted(args.test_root.glob("tx*.hex"), key=lambda path: int(path.stem[2:]))
    for path in files:
        raw = path.read_text().strip()
        tx_hash = rpc(args.qtsos, "web3_sha3", [raw])
        hashes.append(tx_hash)
        if args.send_test_transactions and rpc(args.besu, "eth_getTransactionReceipt", [tx_hash]) is None:
            assert rpc(args.qtsos, "eth_sendRawTransaction", [raw]) == tx_hash
    receipts = []
    for tx_hash in hashes:
        deadline = time.monotonic() + 25
        while True:
            found = [rpc(url, "eth_getTransactionReceipt", [tx_hash]) for url in urls]
            if all(receipt is not None for receipt in found):
                break
            if time.monotonic() >= deadline:
                raise RuntimeError("Test transaction not yet synchronized to every node")
            time.sleep(0.2)
        fields = ("transactionHash", "blockHash", "blockNumber", "gasUsed", "cumulativeGasUsed",
                  "status", "logsBloom", "logs", "effectiveGasPrice", "contractAddress")
        for other in found[1:]:
            for field in fields:
                assert found[0].get(field) == other.get(field), (field, found[0].get(field), other.get(field))
        receipts.append({"hash": tx_hash, "block": found[0]["blockNumber"],
                         "gasUsed": found[0]["gasUsed"], "logs": len(found[0]["logs"])})
    heads = [int(rpc(url, "eth_blockNumber"), 16) for url in urls]
    common = min(heads)
    blocks = [rpc(url, "eth_getBlockByNumber", [hex(common), False]) for url in urls]
    fields = ("hash", "stateRoot", "transactionsRoot", "receiptsRoot", "gasUsed")
    for other in blocks[1:]:
        for field in fields:
            assert blocks[0][field] == other[field], field
    logs = [[] for _ in urls]
    for first in range(0, common + 1, 1024):
        log_filter = {"fromBlock": hex(first), "toBlock": hex(min(first + 1023, common)), "address": public["contract"]}
        for result, url in zip(logs, urls):
            result.extend(rpc(url, "eth_getLogs", [log_filter]))
    assert all(logs[0] == value for value in logs[1:])
    report = {"testChainId": 188868, "nativeP2P": True,
              "versions": [rpc(url, "web3_clientVersion") for url in urls],
              "heads": heads, "commonHeight": common,
              "commonBlock": {field: blocks[0][field] for field in fields},
              "receipts": receipts, "matchingLogs": len(logs[0]),
              "reverseBesuSync": args.reader is not None}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
