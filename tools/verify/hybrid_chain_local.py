#!/usr/bin/env python3
"""Local header-committed hybrid registry, admission, restart, P2P and legacy compatibility acceptance."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import urllib.request
from branding_compatibility import Check


class HybridChainCheck(Check):
    def rejected_rpc(self, actor, method, params):
        request = urllib.request.Request("http://127.0.0.1:" + str(actor["http"]),
            data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode(),
            headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=10) as response:
            value = json.load(response)
        assert "error" in value, value
        return value["error"]

    def sign_transaction(self, name, wallet, nonce, to, value=0, input_data="0x", gas=21000):
        path = self.root / (name + ".transaction.json")
        path.write_text(json.dumps({"chainId": 188868, "type": 2, "nonce": nonce, "gas": gas,
            "maxFeePerGas": 3_000_000_000, "maxPriorityFeePerGas": 1_000_000_000,
            "to": to, "value": value, "input": input_data}))
        signed = self.cli(self.args.current, "tx", "sign", "--keystore", wallet,
                          "--password-file", self.password, "--transaction", path)
        raw = self.root / (name + ".raw.hex"); raw.write_text(signed["raw"])
        return signed, raw

    def witness(self, name, registry, digest, pq, raw, start):
        output = self.root / (name + ".qha")
        self.cli(self.args.current, "auth", "sign", "--registry", registry,
                 "--registry-hash", digest, "--pq-keystore", pq, "--pq-password-file", self.password,
                 "--purpose", "transaction", "--payload", raw, "--hex-payload",
                 "--from-height", start, "--valid-until", start + 1000, "--out", output)
        return "0x" + output.read_bytes().hex()

    def receipt(self, actor, raw_hash):
        result = self.until(lambda: self.rpc(actor, "eth_getTransactionReceipt", [raw_hash]))
        assert result["status"] == "0x1", result
        return result

    def run(self):
        current = self.args.current
        caps = self.cli(current, "capabilities")
        assert caps["post_quantum"]["local_profile"]["activation_supported"]
        assert caps["post_quantum"]["consensus_enforcement"]
        assert caps["post_quantum"]["default_profile"] == "legacy"
        self.report["format"] = "QTSOS_HYBRID_CHAIN_LOCAL_V1"
        self.report["binarySha256"] = hashlib.sha256(current.read_bytes()).hexdigest()
        fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(fixture)], check=True, capture_output=True)
        original_genesis = fixture / "genesis.json"
        self.password = self.root / "password"
        self.password.write_text("public-local-hybrid-chain-password\n"); self.password.chmod(0o600)
        self.keystore = self.root / "validator.json"
        owner = self.cli(current, "wallet", "import", "--private-key-file", fixture / "besu-test-key",
                         "--keystore", self.keystore, "--password-file", self.password)["address"]
        user_wallet = self.root / "user.json"
        user = self.cli(current, "wallet", "import", "--private-key-file", fixture / "besu-candidate-key",
                        "--keystore", user_wallet, "--password-file", self.password)["address"]
        pq_owner, pq_user, pq_new = [self.root / n for n in ["owner.pq-keystore", "user.pq-keystore", "new.pq-keystore"]]
        for key in [pq_owner, pq_user, pq_new]:
            self.cli(current, "auth", "keygen", "--pq-keystore", key, "--pq-password-file", self.password)
        keys = self.root / "bootstrap.json"
        keys.write_text(json.dumps([{"signer": owner, "publicKey": json.loads(pq_owner.read_text())["public_key"]}]))
        self.genesis = self.root / "hybrid.genesis.json"
        created = self.cli(current, "auth", "local-genesis", "--genesis", original_genesis,
                           "--genesis-keys", keys, "--activation-height", 1, "--out", self.genesis)
        actor = {"http": self.port(), "p2p": self.port(), "chain": self.root / "hybrid-chain", "node": self.root / "hybrid-node"}
        self.actors["hybrid"] = actor
        chain_args = ["--genesis", self.genesis, "--chain-dir", actor["chain"]]
        initial = self.cli(current, "init", *chain_args)
        assert initial["schema_version"] == 4
        registry0 = self.root / "registry0.json"
        r0 = self.cli(current, "auth", "export-registry", *chain_args, "--out", registry0)
        signed, raw = self.sign_transaction("fund-user", self.keystore, 0, user, 10**18)
        proof = self.witness("fund-user", registry0, r0["registryHash"], pq_owner, raw, 0)
        warmup = self.start("hybrid", current, "hybrid-pool-warmup")
        self.rejected_rpc(warmup, "eth_sendRawTransaction", [signed["raw"]])
        damaged = proof[:-2] + ("00" if proof[-2:] != "00" else "01")
        self.rejected_rpc(warmup, "qtsos_sendHybridTransaction", [damaged])
        assert self.rpc(warmup, "qtsos_sendHybridTransaction", [proof]) == signed["hash"]
        self.stop(warmup)
        validator = self.start("hybrid", current, "hybrid-validator-1", validator=True)
        reader = self.start("hybrid-reader", current, "hybrid-reader", peer=validator["startup"]["enode"])
        fund = self.receipt(validator, signed["hash"])
        self.record("committed genesis profile, mandatory admission and persisted witness recovery work",
                    genesisHash=created["genesisHash"], schema=4, transaction=signed["hash"], block=fund["blockNumber"])

        effective = self.head(validator) + 12
        cert1 = self.root / "binding1.json"
        self.cli(current, "auth", "bind", "--registry", registry0, "--registry-hash", r0["registryHash"],
                 "--pq-keystore", pq_user, "--pq-password-file", self.password,
                 "--wallet-keystore", user_wallet, "--wallet-password-file", self.password,
                 "--epoch", 1, "--effective-height", effective, "--out", cert1)
        data = self.cli(current, "auth", "registration-data", "--binding", cert1)
        registration, raw = self.sign_transaction("enroll", user_wallet, 0, data["to"], input_data=data["input"], gas=800000)
        enroll_proof = self.witness("enroll", registry0, r0["registryHash"], pq_user, raw, 0)
        self.rejected_rpc(validator, "eth_sendRawTransaction", [registration["raw"]])
        self.rpc(validator, "qtsos_sendHybridTransaction", [enroll_proof])
        enrolled = self.receipt(validator, registration["hash"])
        assert int(enrolled["gasUsed"], 16) > 21000 and int(enrolled["blockNumber"], 16) < effective
        self.until(lambda: self.head(validator) + 1 >= effective)
        root1 = self.rpc(validator, "qtsos_getHybridState", [user])
        assert root1["key"]["epoch"] == 1 and root1["registryRoot"] != r0["registryHash"]
        self.stop(validator)
        registry1 = self.root / "registry1.json"
        r1 = self.cli(current, "auth", "export-registry", *chain_args, "--out", registry1)
        start = self.cli(current, "status", *chain_args)["head"]["number"] + 1
        transfer, raw = self.sign_transaction("user-transfer", user_wallet, 1, "0x" + "00"*19 + "50", 7)
        transfer_proof = self.witness("user-transfer", registry1, r1["registryHash"], pq_user, raw, start)
        validator = self.start("hybrid", current, "hybrid-validator-2", validator=True)
        self.rpc(validator, "qtsos_sendHybridTransaction", [transfer_proof])
        self.receipt(validator, transfer["hash"])
        self.record("paid first enrollment is chain-committed and its key authorizes later transactions",
                    enrollment=registration["hash"], gasUsed=enrolled["gasUsed"], effectiveHeight=effective, registryRoot=root1["registryRoot"])

        effective2 = self.head(validator) + 12
        cert2 = self.root / "binding2.json"
        self.cli(current, "auth", "bind", "--registry", registry1, "--registry-hash", r1["registryHash"],
                 "--pq-keystore", pq_new, "--pq-password-file", self.password,
                 "--wallet-keystore", user_wallet, "--wallet-password-file", self.password,
                 "--previous-keystore", pq_user, "--previous-password-file", self.password,
                 "--epoch", 2, "--effective-height", effective2, "--out", cert2)
        data = self.cli(current, "auth", "registration-data", "--binding", cert2)
        rotation, raw = self.sign_transaction("rotate", user_wallet, 2, data["to"], input_data=data["input"], gas=800000)
        rotate_proof = self.witness("rotate", registry1, r1["registryHash"], pq_user, raw, start)
        self.rpc(validator, "qtsos_sendHybridTransaction", [rotate_proof]); self.receipt(validator, rotation["hash"])
        old_transfer, raw = self.sign_transaction("after-rotation", user_wallet, 3, "0x" + "00"*19 + "50", 9)
        stale = self.witness("stale", registry1, r1["registryHash"], pq_user, raw, start)
        self.until(lambda: self.head(validator) + 1 >= effective2)
        self.rejected_rpc(validator, "qtsos_sendHybridTransaction", [stale])
        self.stop(validator)
        registry2 = self.root / "registry2.json"
        r2 = self.cli(current, "auth", "export-registry", *chain_args, "--out", registry2)
        start2 = self.cli(current, "status", *chain_args)["head"]["number"]
        fresh = self.witness("fresh", registry2, r2["registryHash"], pq_new, raw, start2 + 1)
        validator = self.start("hybrid", current, "hybrid-validator-3", validator=True)
        self.rpc(validator, "qtsos_sendHybridTransaction", [fresh])
        last = self.receipt(validator, old_transfer["hash"])
        self.record("rotation requires old-key approval and the complete transaction witness; old epochs expire",
                    rotation=rotation["hash"], newEffectiveHeight=effective2, registryRoot=r2["registryHash"], unchangedTransactionHash=old_transfer["hash"])
        target = int(last["blockNumber"], 16)
        self.until(lambda: self.head(reader) >= target)
        transactions = 0
        for height in range(target + 1):
            a = self.rpc(validator, "eth_getBlockByNumber", [hex(height), False])
            b = self.rpc(reader, "eth_getBlockByNumber", [hex(height), False])
            assert a == b, height
            ar = self.rpc(validator, "eth_getBlockReceipts", [hex(height)])
            assert ar == self.rpc(reader, "eth_getBlockReceipts", [hex(height)]), height
            transactions += len(ar)
        assert transactions == 5, transactions
        assert self.rpc(reader, "qtsos_getHybridState", [user])["key"]["epoch"] == 2
        self.stop(reader); self.stop(validator)
        for item in [actor, reader]:
            self.cli(current, "audit", "--genesis", self.genesis, "--chain-dir", item["chain"])
        previous_supports_profile = False
        if self.args.previous:
            previous_caps = self.cli(self.args.previous, "capabilities")
            previous_supports_profile = previous_caps.get("post_quantum", {}).get("local_profile", {}).get("activation_supported", False)
            result = subprocess.run([str(self.args.previous), "status", *map(str, chain_args)], capture_output=True, timeout=30)
            if previous_supports_profile:
                assert result.returncode == 0
                assert json.loads(result.stdout) == self.cli(current, "status", *chain_args)
                self.cli(self.args.previous, "audit", *chain_args)
            else:
                assert result.returncode != 0
        self.record("native peer re-execution agrees on every block and receipt; stopped databases audit",
                    lastComparedBlock=target, transactions=transactions,
                    previousClientRejectsNewProfile=bool(self.args.previous) and not previous_supports_profile,
                    previousClientHybridDatabaseCompatible=bool(self.args.previous) and previous_supports_profile)

        self.genesis = original_genesis
        legacy = self.start("legacy", current, "hybrid-legacy-compatibility", validator=True)
        tx = self.rpc(legacy, "eth_sendRawTransaction", [(fixture / "tx0.hex").read_text().strip()])
        self.receipt(legacy, tx); self.stop(legacy)
        legacy_args = ["--genesis", self.genesis, "--chain-dir", legacy["chain"]]
        assert self.cli(current, "status", *legacy_args)["schema_version"] == 2
        if self.args.previous:
            assert self.cli(self.args.previous, "status", *legacy_args) == self.cli(current, "status", *legacy_args)
            self.cli(self.args.previous, "audit", *legacy_args)
        self.record("legacy genesis retains original admission and old-client database compatibility",
                    previousClientDatabaseCompatible=bool(self.args.previous))
        self.report["capabilities"] = caps["post_quantum"]
        self.report["passed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/interop-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/hybrid-chain-local.json"))
    args = parser.parse_args(); args.history_window = None
    for name in ["current", "previous", "fixture"]:
        if getattr(args, name): setattr(args, name, getattr(args, name).resolve(strict=True))
    check = HybridChainCheck(args)
    try: check.run()
    except Exception as error:
        check.report["error"] = str(error); raise
    finally: check.finish()
    if not check.report["passed"]: raise RuntimeError("hybrid-chain validation or owned-service cleanup failed")
    print("PASS local hybrid chain, P2P re-execution, restart and legacy compatibility", flush=True)


if __name__ == "__main__": main()
