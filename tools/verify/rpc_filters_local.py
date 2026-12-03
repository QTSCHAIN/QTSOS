#!/usr/bin/env python3
"""Verify polling filters with public fixtures on loopback-only chain 188868."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

from branding_compatibility import Check


class FilterCheck(Check):
    def missing(self, actor, method, params):
        try:
            self.rpc(actor, method, params)
        except RuntimeError as error:
            assert "filter not found or expired" in str(error), str(error)
        else:
            raise AssertionError("expected an invalidated filter")

    def run(self):
        current = self.args.current
        caps = self.cli(current, "capabilities")
        assert caps["rpc_compatibility"]["polling_filters"] is True
        assert caps["storage"]["bonsai_import_tools"] is False
        self.report["format"] = "QTSOS_RPC_FILTER_ACCEPTANCE_V1"
        self.report["binarySha256"] = hashlib.sha256(current.read_bytes()).hexdigest()
        fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(fixture)], check=True, capture_output=True)
        self.genesis = fixture / "genesis.json"
        assert json.loads(self.genesis.read_text())["config"]["chainId"] == 188868
        self.password = self.root / "password"
        self.password.write_text("public-local-filter-test-password\n")
        self.password.chmod(0o600)
        self.keystore = self.root / "validator.json"
        self.cli(current, "wallet", "import", "--private-key-file", fixture / "besu-test-key",
                 "--keystore", self.keystore, "--password-file", self.password)
        validator = self.start("validator", current, "filter-validator", validator=True)
        matrix = self.rpc(validator, "qtsos_rpcCapabilities", [])
        assert matrix["filterDefaults"] == caps["rpc_compatibility"]["polling_filter_defaults"]
        assert self.rpc(validator, "qtsos_status", [])["rpcFilters"]["limits"] == matrix["filterDefaults"]
        self.report["filterDefaults"] = matrix["filterDefaults"]
        contract = "0x" + "00" * 19 + "60"
        blocks = self.rpc(validator, "eth_newBlockFilter", [])
        pending = self.rpc(validator, "eth_newPendingTransactionFilter", [])
        logs = self.rpc(validator, "eth_newFilter", [{"fromBlock": "earliest", "address": contract}])
        hashes = []
        for nonce in [0, 1]:
            raw = (fixture / ("tx" + str(nonce) + ".hex")).read_text().strip()
            tx_hash = self.rpc(validator, "eth_sendRawTransaction", [raw])
            try:
                assert self.rpc(validator, "eth_sendRawTransaction", [raw]) == tx_hash
            except RuntimeError as error:
                # A one-second validator can commit between the two HTTP requests.
                # A confirmed duplicate is correctly rejected as a stale nonce.
                assert "nonce" in str(error).lower(), str(error)
                assert self.rpc(validator, "eth_getTransactionReceipt", [tx_hash]) is not None
            hashes.append(tx_hash)
        assert self.rpc(validator, "eth_getFilterChanges", [pending]) == hashes
        assert self.rpc(validator, "eth_getFilterChanges", [pending]) == []
        self.record("pool admission hashes preserve order and suppress duplicate submissions", transactions=hashes)
        receipt = self.until(lambda: self.rpc(validator, "eth_getTransactionReceipt", [hashes[1]]))
        assert receipt["status"] == "0x1" and len(receipt["logs"]) == 1
        expected = receipt["logs"]
        assert self.rpc(validator, "eth_getFilterLogs", [logs]) == expected
        assert self.rpc(validator, "eth_getFilterChanges", [logs]) == expected
        assert self.rpc(validator, "eth_getFilterChanges", [logs]) == []
        assert self.rpc(validator, "eth_getFilterLogs", [logs]) == expected
        block_hashes = self.rpc(validator, "eth_getFilterChanges", [blocks])
        assert receipt["blockHash"] in block_hashes and len(block_hashes) == len(set(block_hashes))
        numbers = [int(self.rpc(validator, "eth_getBlockByHash", [h, False])["number"], 16) for h in block_hashes]
        assert numbers == sorted(numbers)
        self.record("block hashes and log deltas agree with committed receipts", blockNumbers=numbers,
                    receiptBlock=receipt["blockNumber"], logCount=len(expected))
        late = self.rpc(validator, "eth_newFilter", [{"fromBlock": "earliest", "address": contract}])
        assert self.rpc(validator, "eth_getFilterChanges", [late]) == []
        assert self.rpc(validator, "eth_getFilterLogs", [late]) == expected
        assert self.rpc(validator, "eth_uninstallFilter", [logs]) is True
        assert self.rpc(validator, "eth_uninstallFilter", [logs]) is False
        self.missing(validator, "eth_getFilterChanges", [logs])
        self.record("historical reads do not drain deltas and late filters do not replay history")
        self.stop(validator)
        chain_args = ["--genesis", self.genesis, "--chain-dir", validator["chain"]]
        if self.args.previous:
            assert self.cli(self.args.previous, "status", *chain_args) == self.cli(current, "status", *chain_args)
            self.cli(self.args.previous, "audit", *chain_args)
        reader = self.start("validator", current, "filter-reopened-reader")
        self.missing(reader, "eth_getFilterChanges", [blocks])
        assert self.rpc(reader, "qtsos_status", [])["rpcFilters"]["active"] == 0
        fresh = self.rpc(reader, "eth_newPendingTransactionFilter", [])
        assert self.rpc(reader, "eth_getFilterChanges", [fresh]) == []
        tx_hash = self.rpc(reader, "eth_sendRawTransaction", [(fixture / "tx2.hex").read_text().strip()])
        assert self.rpc(reader, "eth_getFilterChanges", [fresh]) == [tx_hash]
        self.stop(reader)
        self.cli(current, "audit", *chain_args)
        self.record("restart invalidates handles, old client audits the database, and fresh filters work",
                    previousClientCompatible=bool(self.args.previous))
        self.report["passed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/interop-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/rpc-filters-local.json"))
    args = parser.parse_args()
    args.history_window = None
    for name in ["current", "previous", "fixture"]:
        if getattr(args, name):
            setattr(args, name, getattr(args, name).resolve(strict=True))
    check = FilterCheck(args)
    try:
        check.run()
    except Exception as error:
        check.report["error"] = str(error)
        raise
    finally:
        check.finish()
    if not check.report["passed"]:
        raise RuntimeError("local filter validation or cleanup failed")
    print("PASS local polling filter and cleanup checks", flush=True)


if __name__ == "__main__":
    main()
