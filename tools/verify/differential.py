#!/usr/bin/env python3
"""Read-only QTSOS/Besu historical comparison with durable, resumable reports."""
import argparse
import json
import os
from pathlib import Path
import sys
import urllib.error
import urllib.parse
import urllib.request


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Rpc:
    def __init__(self, url):
        parsed = urllib.parse.urlparse(url)
        if parsed.scheme not in ("http", "https") or not parsed.hostname or parsed.fragment:
            raise ValueError("RPC endpoint must be HTTP(S) without a fragment")
        self.url = url
        self.next_id = 0
        self.opener = urllib.request.build_opener(NoRedirect)

    def batch(self, calls):
        body = []
        for method, params in calls:
            self.next_id += 1
            body.append({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        request = urllib.request.Request(self.url, data=json.dumps(body).encode(),
                                         headers={"Content-Type": "application/json"})
        try:
            with self.opener.open(request, timeout=30) as response:
                raw = response.read(16 * 1024 * 1024 + 1)
        except Exception:
            raise RuntimeError("RPC transport failed; endpoints are omitted from diagnostics") from None
        if len(raw) > 16 * 1024 * 1024:
            raise RuntimeError("RPC batch response exceeds 16 MiB; reduce --batch-size")
        values = json.loads(raw)
        if not isinstance(values, list) or len(values) != len(body):
            raise RuntimeError("Malformed RPC batch response")
        by_id = {}
        for value in values:
            if not isinstance(value, dict) or value.get("jsonrpc") != "2.0" or value.get("id") in by_id:
                raise RuntimeError("Malformed or duplicate RPC response ID")
            by_id[value.get("id")] = value
        result = []
        for item in body:
            value = by_id.get(item["id"], {})
            if "error" in value:
                code = value["error"].get("code")
                raise RuntimeError(f"RPC {item['method']} returned error code {code}")
            if "result" not in value:
                raise RuntimeError("RPC response ID/result mismatch")
            result.append(value["result"])
        return result

    def call(self, method, params):
        return self.batch([(method, params)])[0]


def equal(left, right, where):
    if left != right:
        raise RuntimeError(f"Differential mismatch: {where}")


def save(path, report):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    with temporary.open("w") as file:
        json.dump(report, file, indent=2)
        file.write("\n")
        file.flush()
        os.fsync(file.fileno())
    temporary.replace(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--qtsos", required=True)
    parser.add_argument("--besu", required=True)
    parser.add_argument("--expected-chain-id", type=int, default=88868)
    parser.add_argument("--from-block", type=int, default=0)
    parser.add_argument("--to-block", type=int)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--state-address", action="append", default=[])
    args = parser.parse_args()
    if not 1 <= args.batch_size <= 32 or args.from_block < 0:
        raise ValueError("Invalid batch size or starting height")
    local, reference = Rpc(args.qtsos), Rpc(args.besu)
    identity_calls = [("eth_chainId", []), ("eth_getBlockByNumber", ["0x0", False]), ("eth_blockNumber", [])]
    local_identity, remote_identity = local.batch(identity_calls), reference.batch(identity_calls)
    equal(int(local_identity[0], 16), args.expected_chain_id, "local chain ID")
    equal(int(remote_identity[0], 16), args.expected_chain_id, "Besu chain ID")
    genesis = local_identity[1]["hash"]
    equal(genesis, remote_identity[1]["hash"], "genesis hash")
    target = args.to_block if args.to_block is not None else min(int(local_identity[2], 16), int(remote_identity[2], 16))
    if target < args.from_block or target > min(int(local_identity[2], 16), int(remote_identity[2], 16)):
        raise ValueError("Target is outside the common available range")
    if args.report.exists() and not args.resume:
        raise ValueError("Report already exists; use --resume or a new path")
    report = {"format": "QTSOS_BESU_DIFFERENTIAL_V1", "chainId": args.expected_chain_id,
              "genesisHash": genesis, "fromBlock": args.from_block, "targetBlock": target,
              "lastVerifiedBlock": None, "lastVerifiedHash": None, "comparedTransactions": 0,
              "complete": False, "stateAddressesVerified": [], "scope": "RPC block fields and every stored transaction receipt in the recorded range"}
    first = args.from_block
    if args.resume:
        previous = json.loads(args.report.read_text())
        for field in ("format", "chainId", "genesisHash", "fromBlock"):
            equal(previous.get(field), report[field], f"checkpoint {field}")
        last = previous.get("lastVerifiedBlock")
        if last is not None:
            if last > target:
                raise ValueError("Checkpoint exceeds target height")
            for client in (local, reference):
                anchor = client.call("eth_getBlockByNumber", [hex(last), False])
                equal(anchor["hash"], previous["lastVerifiedHash"], "resume anchor hash")
            first = last + 1
        report.update(previous)
        report["targetBlock"] = target
        report["complete"] = False
    block_fields = ("number", "hash", "parentHash", "stateRoot", "transactionsRoot", "receiptsRoot",
                    "gasUsed", "gasLimit", "timestamp", "baseFeePerGas", "logsBloom", "transactions")
    receipt_fields = ("transactionHash", "transactionIndex", "blockHash", "blockNumber", "from", "to",
                      "gasUsed", "cumulativeGasUsed", "status", "type", "logsBloom", "logs",
                      "effectiveGasPrice", "contractAddress")
    for start in range(first, target + 1, args.batch_size):
        heights = list(range(start, min(start + args.batch_size, target + 1)))
        calls = [("eth_getBlockByNumber", [hex(height), False]) for height in heights]
        own, upstream = local.batch(calls), reference.batch(calls)
        count = 0
        for height, left, right in zip(heights, own, upstream):
            if left is None or right is None:
                raise RuntimeError(f"Missing block {height}")
            equal(left.get("number"), hex(height), f"block {height} requested number")
            for field in block_fields:
                equal(left.get(field), right.get(field), f"block {height} {field}")
            if report["lastVerifiedHash"] is not None:
                equal(left["parentHash"], report["lastVerifiedHash"], f"block {height} continuity")
            transactions = left["transactions"]
            for offset in range(0, len(transactions), args.batch_size):
                txs = transactions[offset:offset + args.batch_size]
                receipts = [("eth_getTransactionReceipt", [tx]) for tx in txs]
                a, b = local.batch(receipts), reference.batch(receipts)
                for tx, x, y in zip(txs, a, b):
                    if x is None or y is None:
                        raise RuntimeError(f"Missing receipt in block {height}")
                    equal(x.get("transactionHash"), tx, f"block {height} receipt transaction")
                    equal(x.get("blockHash"), left["hash"], f"block {height} receipt block")
                    for field in receipt_fields:
                        equal(x.get(field), y.get(field), f"receipt {tx} {field}")
            report["comparedTransactions"] += len(transactions)
            report["lastVerifiedBlock"] = height
            report["lastVerifiedHash"] = left["hash"]
            count += 1
        save(args.report, report)
        if heights[-1] == target or heights[-1] % 1024 < count:
            print(f"Compared through block {heights[-1]} / {target}", flush=True)
    if args.state_address:
        # State comparison requires a fixed local head; never compare mismatched latest states.
        height = int(local.call("eth_blockNumber", []), 16)
        calls = [(method, [address, hex(height)]) for address in args.state_address
                 for method in ("eth_getBalance", "eth_getTransactionCount", "eth_getCode")]
        for offset in range(0, len(calls), args.batch_size):
            a, b = local.batch(calls[offset:offset + args.batch_size]), reference.batch(calls[offset:offset + args.batch_size])
            equal(a, b, f"account state at block {height}")
        equal(int(local.call("eth_blockNumber", []), 16), height, "local state changed during comparison; retry with a fixed head")
        report["stateAddressesVerified"] = args.state_address
        report["stateHeight"] = height
    report["complete"] = True
    save(args.report, report)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"Verification failed: {error}", file=sys.stderr)
        sys.exit(1)
