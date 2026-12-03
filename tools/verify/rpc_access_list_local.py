#!/usr/bin/env python3
"""Verify bounded access-list generation using public test keys and a loopback-only chain."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import urllib.request

from branding_compatibility import Check


class AccessListCheck(Check):
    def rejected(self, actor, params, code):
        request = urllib.request.Request("http://127.0.0.1:" + str(actor["http"]),
            data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": "eth_createAccessList",
                             "params": params}).encode(),
            headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=5) as response:
            body = json.load(response)
        assert body["error"]["code"] == code, body

    def run(self):
        current = self.args.current
        caps = self.cli(current, "capabilities")
        assert caps["rpc_compatibility"]["access_list_generation"] is True
        assert caps["storage"]["bonsai_import_tools"] is False
        self.report["format"] = "QTSOS_ACCESS_LIST_ACCEPTANCE_V1"
        self.report["binarySha256"] = hashlib.sha256(current.read_bytes()).hexdigest()
        self.report["limits"] = caps["rpc_compatibility"]["access_list_limits"]
        fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(fixture)], check=True, capture_output=True)
        self.genesis = fixture / "genesis.json"
        genesis = json.loads(self.genesis.read_text())
        assert genesis["config"]["chainId"] == 188868
        sender = next(a for a, state in genesis["alloc"].items() if int(state.get("balance", "0"), 0) > 0)
        self.password = self.root / "password"
        self.password.write_text("public-local-access-list-test-password\n")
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
        validator = self.start("validator", current, "access-list-validator", validator=True)
        for name in ["tx0.hex", "tx1.hex"]:
            tx_hash = self.rpc(validator, "eth_sendRawTransaction", [(fixture / name).read_text().strip()])
            self.until(lambda: self.rpc(validator, "eth_getTransactionReceipt", [tx_hash]))
        self.stop(validator)
        reader = self.start("validator", current, "access-list-reader")
        matrix = self.rpc(reader, "qtsos_rpcCapabilities", [])
        assert matrix["accessListLimits"] == self.report["limits"]
        entry = next(m for m in matrix["methods"] if m["method"] == "eth_createAccessList")
        assert entry["status"] == "partial" and entry["transports"] == ["http", "websocket"]
        block = self.rpc(reader, "eth_getBlockByNumber", ["latest", False])
        selector = {"blockHash": block["hash"], "requireCanonical": True}
        contract = "0x" + "00" * 19 + "60"
        slot = "0x" + "00" * 32
        call = {"from": sender, "to": contract, "gas": "0x186a0"}
        result = self.rpc(reader, "eth_createAccessList", [call, selector])
        assert result["accessList"] == [{"address": contract, "storageKeys": [slot]}], result
        assert "error" not in result and int(result["gasUsed"], 16) > 21000
        assert self.rpc(reader, "eth_call", [{**call, "accessList": result["accessList"]}, selector]) == "0x" + "00" * 31 + "2a"
        self.record("default capability and runtime catalog match bounded access-list execution",
                    blockHash=block["hash"], stateRoot=block["stateRoot"], result=result)
        seeded = {**call, "accessList": [{"address": contract, "storageKeys": [slot, slot]},
                                        {"address": sender, "storageKeys": []}]}
        assert self.rpc(reader, "eth_createAccessList", [seeded, block["number"]]) == result
        historic = self.rpc(reader, "eth_createAccessList", [call, "0x0"])
        assert historic["accessList"] == result["accessList"]
        self.record("seeds normalize and retained genesis remains independently selectable",
                    currentGas=result["gasUsed"], genesisGas=historic["gasUsed"])
        reverted = self.rpc(reader, "eth_createAccessList", [{"to": "0x" + "00" * 19 + "61"}, selector])
        assert reverted["error"] == "execution reverted"
        created = self.rpc(reader, "eth_createAccessList", [{"from": sender,
            "data": "0x602a60005500", "nonce": "0x7", "type": "0x4", "gas": "0x186a0"}, selector])
        assert len(created["accessList"]) == 1 and created["accessList"][0]["storageKeys"] == [slot]
        assert created["gasUsed"] == hex(77378) and "error" not in created
        assert self.rpc(reader, "eth_getCode", [created["accessList"][0]["address"], "latest"]) == "0x"
        self.record("revert results and explicit creation nonce are read-only simulations",
                    constructor=created, revertError=reverted["error"])
        self.rejected(reader, [call, "pending"], -32001)
        self.rejected(reader, [call, "latest", {}], -32602)
        self.rejected(reader, [{**call, "nonce": "0x00"}], -32602)
        self.rejected(reader, [{**call, "gas": hex(5_000_001)}], -32005)
        self.rejected(reader, [{**call, "data": "0x" + "00" * 131073}], -32602)
        self.rejected(reader, [{**call, "accessList": [{"address": contract, "storageKeys": [slot] * 4097}]}], -32005)
        self.rejected(reader, [{"to": contract, "value": "0x1"}], -32000)
        assert self.rpc(reader, "eth_createAccessList", [call, selector]) == result
        assert self.rpc(reader, "eth_getTransactionCount", [sender, "latest"]) == "0x2"
        assert self.rpc(reader, "eth_getBlockByNumber", ["latest", False]) == block
        self.stop(reader)
        before = self.cli(current, "status", *chain_args)
        self.cli(current, "audit", *chain_args)
        self.record("malformed, unavailable-state and budget failures leave canonical state unchanged")
        self.cli(current, "prune-state", *chain_args)
        if self.args.previous:
            assert self.cli(self.args.previous, "status", *chain_args) == before
            self.cli(self.args.previous, "audit", *chain_args)
        reopened = self.start("validator", current, "access-list-reopened-reader")
        assert self.rpc(reopened, "eth_createAccessList", [call, selector]) == result
        self.stop(reopened)
        assert self.cli(current, "status", *chain_args) == before
        self.record("prune/restart preserves lists and previous executable audits the same database",
                    previousClientDatabaseCompatible=bool(self.args.previous))
        self.report["passed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/interop-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/access-list-local.json"))
    args = parser.parse_args()
    args.history_window = 8
    for name in ["current", "previous", "fixture"]:
        if getattr(args, name):
            setattr(args, name, getattr(args, name).resolve(strict=True))
    check = AccessListCheck(args)
    try:
        check.run()
    except Exception as error:
        check.report["error"] = str(error)
        raise
    finally:
        check.finish()
    if not check.report["passed"]:
        raise RuntimeError("local access-list validation or cleanup failed")
    print("PASS local access-list execution, restart and cleanup checks", flush=True)


if __name__ == "__main__":
    main()
