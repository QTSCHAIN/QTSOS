#!/usr/bin/env python3
"""Exercise receipt/index/proof RPC using a public-key, loopback-only local validator."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

from branding_compatibility import Check


class ProofCheck(Check):
    def run(self):
        current = self.args.current
        caps = self.cli(current, "capabilities")
        for name in ["account_storage_proofs", "block_receipts", "block_index_transactions"]:
            assert caps["rpc_compatibility"][name] is True
        assert caps["storage"]["bonsai_import_tools"] is False
        self.report["format"] = "QTSOS_RPC_PROOF_ACCEPTANCE_V1"
        self.report["binarySha256"] = hashlib.sha256(current.read_bytes()).hexdigest()
        fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(fixture)], check=True, capture_output=True)
        self.genesis = fixture / "genesis.json"
        assert json.loads(self.genesis.read_text())["config"]["chainId"] == 188868
        self.password = self.root / "password"
        self.password.write_text("public-local-rpc-proof-test-password\n")
        self.password.chmod(0o600)
        self.keystore = self.root / "validator.json"
        self.cli(current, "wallet", "import", "--private-key-file", fixture / "besu-test-key",
                 "--keystore", self.keystore, "--password-file", self.password)
        actor = {"http": self.port(), "p2p": self.port(),
                 "chain": self.root / "validator-chain", "node": self.root / "validator-network"}
        self.actors["validator"] = actor
        chain_args = ["--genesis", self.genesis, "--chain-dir", actor["chain"]]
        self.cli(current, "init", *chain_args)
        self.cli(current, "state-history", *chain_args, "--window", 8)
        validator = self.start("validator", current, "proof-validator", validator=True)
        matrix = self.rpc(validator, "qtsos_rpcCapabilities", [])
        assert matrix["proofLimits"]["maxStorageKeys"] == caps["rpc_compatibility"]["proof_storage_keys_max"]
        assert matrix["proofLimits"]["maxRawNodeBytes"] == caps["rpc_compatibility"]["proof_raw_bytes_max"]
        tx_hash = self.rpc(validator, "eth_sendRawTransaction", [(fixture / "tx0.hex").read_text().strip()])
        receipt = self.until(lambda: self.rpc(validator, "eth_getTransactionReceipt", [tx_hash]))
        height = receipt["blockNumber"]
        block = self.rpc(validator, "eth_getBlockByNumber", [height, True])
        index = int(receipt["transactionIndex"], 16)
        transaction = self.rpc(validator, "eth_getTransactionByHash", [tx_hash])
        for selector in [height, block["hash"], {"blockNumber": height},
                         {"blockHash": block["hash"], "requireCanonical": True}]:
            receipts = self.rpc(validator, "eth_getBlockReceipts", [selector])
            assert receipts[index] == receipt
            assert len(receipts) == len(block["transactions"])
        assert self.rpc(validator, "eth_getTransactionByBlockNumberAndIndex", [height, hex(index)]) == transaction
        assert self.rpc(validator, "eth_getTransactionByBlockHashAndIndex", [block["hash"], hex(index)]) == transaction
        assert self.rpc(validator, "eth_getTransactionByBlockNumberAndIndex", [height, "0xffff"]) is None
        self.record("receipt and index APIs match canonical block and transaction queries",
                    height=height, blockHash=block["hash"], transactions=len(block["transactions"]), transaction=tx_hash)

        sender = transaction["from"]
        proof = self.rpc(validator, "eth_getProof", [sender, ["0x0", "0x01"], {"blockHash": block["hash"], "requireCanonical": True}])
        assert proof["balance"] == self.rpc(validator, "eth_getBalance", [sender, height])
        assert proof["nonce"] == self.rpc(validator, "eth_getTransactionCount", [sender, height])
        assert proof["accountProof"] and len(proof["storageProof"]) == 2
        assert all(entry["value"] == "0x0" and entry["proof"] == [] for entry in proof["storageProof"])
        absent = "0x" + "fe" * 20
        missing = self.rpc(validator, "eth_getProof", [absent, ["0x0"], height])
        assert missing["balance"] == missing["nonce"] == "0x0" and missing["accountProof"]
        self.record("retained EIP-1898 account and absence proofs agree with state queries",
                    stateRoot=block["stateRoot"], storageKeys=[entry["key"] for entry in proof["storageProof"]],
                    cryptographicVerification="separate Rust integration tests use a verifier independent of the proof generator")
        self.stop(validator)
        pruned = self.cli(current, "prune-state", *chain_args)
        assert pruned["stateHistory"]["windowBlocks"] == 8
        assert pruned["stateHistory"]["earliestAvailableBlock"] <= int(height, 16)
        if self.args.previous:
            assert self.cli(self.args.previous, "status", *chain_args) == self.cli(current, "status", *chain_args)
            self.cli(self.args.previous, "audit", *chain_args)
        reader = self.start("validator", current, "proof-reopened-reader")
        assert self.rpc(reader, "eth_getProof", [sender, ["0x0", "0x01"], height]) == proof
        assert self.rpc(reader, "eth_getBlockReceipts", [height])[index] == receipt
        assert self.rpc(reader, "eth_getTransactionByBlockHashAndIndex", [block["hash"], hex(index)]) == transaction
        self.stop(reader)
        self.cli(current, "audit", *chain_args)
        self.record("same database preserves proofs, receipts and indices after pruning and restart",
                    previousClientDatabaseCompatible=bool(self.args.previous), height=height)
        self.report["passed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/interop-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/rpc-proof-local.json"))
    args = parser.parse_args()
    args.history_window = 8
    for name in ["current", "previous", "fixture"]:
        if getattr(args, name):
            setattr(args, name, getattr(args, name).resolve(strict=True))
    check = ProofCheck(args)
    try:
        check.run()
    except Exception as error:
        check.report["error"] = str(error)
        raise
    finally:
        check.finish()
    if not check.report["passed"]:
        raise RuntimeError("local RPC validation or cleanup failed")
    print("PASS local RPC proof, receipt/index and cleanup checks", flush=True)


if __name__ == "__main__":
    main()
