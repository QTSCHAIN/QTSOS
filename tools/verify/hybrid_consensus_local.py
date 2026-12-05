#!/usr/bin/env python3
"""Five isolated hybrid validators, independent signers, round changes and anchored recovery."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
from branding_compatibility import Check


def rlp(data):
    def item(offset):
        tag = data[offset]
        if tag < 128: return bytes([tag]), offset + 1
        if tag < 184: size, start, is_list = tag - 128, offset + 1, False
        elif tag < 192:
            count = tag - 183; size = int.from_bytes(data[offset+1:offset+1+count], "big"); start = offset + 1 + count; is_list = False
        elif tag < 248: size, start, is_list = tag - 192, offset + 1, True
        else:
            count = tag - 247; size = int.from_bytes(data[offset+1:offset+1+count], "big"); start = offset + 1 + count; is_list = True
        end = start + size
        assert end <= len(data)
        if not is_list: return data[start:end], end
        out = []
        while start < end:
            value, start = item(start); out.append(value)
        assert start == end
        return out, end
    value, end = item(0); assert end == len(data); return value


class HybridConsensusCheck(Check):
    def spawn(self, actor, phase, args):
        stdout, stderr = [self.root / (phase + suffix) for suffix in [".stdout", ".stderr"]]
        with stdout.open("wb") as out, stderr.open("wb") as err:
            process = subprocess.Popen([str(self.args.current), *map(str, args)], stdout=out, stderr=err)
        entry = {"phase": phase, "pid": process.pid, "process": process, "stdout": str(stdout), "stderr": str(stderr)}
        actor["running"] = entry; self.processes.append(entry)
        return entry

    def signer_paths(self, index):
        return ["--genesis", self.genesis, "--signer-dir", self.primary[index], "--anchor-dir", self.root / ("a" + str(index))]

    def signer_keys(self, index):
        return ["--keystore", self.fixture / ("validator-%d.json" % index), "--password-file", self.password,
                "--pq-keystore", self.root / ("pq%d.pq-keystore" % index), "--pq-password-file", self.password]

    def admin(self, index, op, *extra):
        return self.cli(self.args.current, "signer", op, "--socket", self.primary[index] / "control.sock",
                        "--admin-token-file", self.root / ("admin%d" % index), *extra)

    def serve(self, index, suffix):
        actor = self.actors.setdefault("signer%d" % index, {})
        entry = self.spawn(actor, "signer-%d-%s" % (index, suffix), ["signer", "serve", *self.signer_paths(index), *self.signer_keys(index)])
        def ready():
            assert entry["process"].poll() is None, Path(entry["stderr"]).read_text()
            return self.admin(index, "status")
        return self.until(ready)

    def grant(self, index, name):
        epoch = self.admin(index, "status")["epoch"]
        path = self.root / ("lease-%d-%d.json" % (index, epoch + 1))
        self.admin(index, "handover", "--expected-epoch", epoch, "--instance-id", name, "--credentials-out", path)
        return path

    def start_node(self, index, validator=True, suffix="initial"):
        actor = self.nodes[index]
        args = ["run", "--genesis", self.genesis, "--chain-dir", actor["chain"], "--node-dir", actor["node"],
                "--network-id", 188868, "--p2p-listen", "127.0.0.1:" + str(actor["p2p"]),
                "--http-listen", "127.0.0.1:" + str(actor["http"]), "--run-seconds", 180]
        for peer in self.enodes:
            if peer != self.enodes[index]: args += ["--peer", peer]
        args += ["--peer", self.reader["startup"]["enode"]]
        if validator:
            lease = self.grant(index, "local-%d-%s" % (index, suffix))
            args += ["--validator-signer-socket", self.primary[index] / "control.sock", "--validator-signer-credentials", lease]
        entry = self.spawn(actor, "validator-%d-%s" % (index, suffix), args)
        def ready():
            assert entry["process"].poll() is None, Path(entry["stderr"]).read_text()
            return json.loads(Path(entry["stdout"]).read_text())
        actor["startup"] = self.until(ready)
        assert actor["startup"]["validator_signing"] == validator
        return actor

    def run(self):
        current = self.args.current
        self.report["format"] = "QTSOS_HYBRID_CONSENSUS_LOCAL_V1"
        self.report["binarySha256"] = hashlib.sha256(current.read_bytes()).hexdigest()
        self.fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(self.fixture)], check=True, capture_output=True)
        self.password = self.fixture / "password"
        public = json.loads((self.fixture / "public.json").read_text())["validators"][:5]
        keys = []
        for index, validator in enumerate(public):
            pq = self.root / ("pq%d.pq-keystore" % index)
            self.cli(current, "auth", "keygen", "--pq-keystore", pq, "--pq-password-file", self.password)
            keys.append({"signer": validator["address"], "publicKey": json.loads(pq.read_text())["public_key"]})
        key_file = self.root / "public-keys.json"; key_file.write_text(json.dumps(keys))
        self.genesis = self.root / "hybrid-consensus.genesis.json"
        created = self.cli(current, "auth", "local-genesis", "--genesis", self.fixture / "genesis.json",
                           "--genesis-keys", key_file, "--activation-height", 1, "--consensus-activation-height", 1, "--out", self.genesis)
        self.primary = [self.root / ("s%d" % i) for i in range(5)]
        for index in range(5):
            initialized = self.cli(current, "signer", "init", *self.signer_paths(index), *self.signer_keys(index),
                                   "--admin-token-out", self.root / ("admin%d" % index))
            assert initialized["hybridConsensus"] and initialized["pqKeyEpoch"] == 1
            self.serve(index, "initial")
        self.reader = super().start("reader", current, "hybrid-consensus-reader")
        self.nodes = []
        for i in range(5):
            actor = {"http": self.port(), "p2p": self.port(), "chain": self.root / ("c%d" % i), "node": self.root / ("n%d" % i)}
            self.actors["validator%d" % i] = actor; self.nodes.append(actor)
        self.enodes = ["enode://" + validator["publicKey"] + "@127.0.0.1:" + str(actor["p2p"]) for validator, actor in zip(public, self.nodes)]
        for i in range(5): self.start_node(i)
        self.until(lambda: min(self.head(n) for n in self.nodes) >= 2)
        assert all(self.rpc(n, "qtsos_status")["consensus"]["hybridConsensus"] for n in self.nodes)
        self.record("five validators finalize using independent hybrid signers", genesisHash=created["genesisHash"], validators=5, requiredCommits=4)

        # A stopped copy of genesis is a trusted offline signing input; its keys remain active here.
        seed_chain = self.root / "signing-input-chain"
        self.cli(current, "init", "--genesis", self.genesis, "--chain-dir", seed_chain)
        registry = self.root / "registry.json"
        snapshot = self.cli(current, "auth", "export-registry", "--genesis", self.genesis, "--chain-dir", seed_chain, "--out", registry)
        tx = self.cli(current, "tx", "sign", "--keystore", self.fixture / "validator-0.json", "--password-file", self.password,
                      "--transaction", self.fixture / "transfer.json")
        raw = self.root / "transfer.hex"; raw.write_text(tx["raw"])
        envelope = self.root / "transfer.qha"
        self.cli(current, "auth", "sign", "--registry", registry, "--registry-hash", snapshot["registryHash"],
                 "--pq-keystore", self.root / "pq0.pq-keystore", "--pq-password-file", self.password,
                 "--purpose", "transaction", "--payload", raw, "--hex-payload", "--from-height", 0, "--valid-until", 1000, "--out", envelope)
        assert self.rpc(self.nodes[0], "qtsos_sendHybridTransaction", ["0x" + envelope.read_bytes().hex()]) == tx["hash"]
        receipt = self.until(lambda: self.rpc(self.reader, "eth_getTransactionReceipt", [tx["hash"]]))
        assert receipt["status"] == "0x1"
        self.record("hybrid consensus commits a hybrid EVM transaction and a native reader re-executes it", transaction=tx["hash"], receiptBlock=receipt["blockNumber"])

        start = self.head(self.nodes[0]); self.stop(self.nodes[2])
        self.until(lambda: self.head(self.nodes[0]) >= start + 7)
        rounds = []
        for height in range(start + 1, self.head(self.nodes[0]) + 1):
            block = self.rpc(self.nodes[0], "eth_getBlockByNumber", [hex(height), False])
            fields = rlp(bytes.fromhex(block["extraData"][2:])); assert len(fields) == 7 and len(fields[4]) == len(fields[6]) >= 4
            rounds.append(int.from_bytes(fields[3], "big"))
        assert any(rounds), rounds
        self.record("four of five validators continue through hybrid round-change certificates", offlineValidator=2, observedRounds=rounds)
        self.start_node(2, suffix="rejoined")
        target = self.head(self.nodes[0]) + 2
        self.until(lambda: min(self.head(n) for n in self.nodes) >= target)

        # Below quorum freezes a common head. Restart the stopped nodes as observers to compare every database.
        for index in [2, 4]: self.stop(self.nodes[index])
        self.start_node(2, validator=False, suffix="observer"); self.start_node(4, validator=False, suffix="observer")
        self.until(lambda: len({self.head(n) for n in [*self.nodes, self.reader]}) == 1)
        target = self.head(self.reader)
        for height in range(target + 1):
            expected = self.rpc(self.reader, "eth_getBlockByNumber", [hex(height), False])
            receipts = self.rpc(self.reader, "eth_getBlockReceipts", [hex(height)])
            for node in self.nodes:
                actual = self.rpc(node, "eth_getBlockByNumber", [hex(height), False])
                # Canonical hashes exclude commit certificates; valid quorum subsets can differ.
                canonical = lambda block: {k: v for k, v in block.items() if k not in ["extraData", "size"]}
                assert canonical(actual) == canonical(expected), height
                if height:
                    certificate = rlp(bytes.fromhex(actual["extraData"][2:]))
                    assert len(certificate) == 7 and len(certificate[4]) == len(certificate[6]) >= 4
                assert self.rpc(node, "eth_getBlockReceipts", [hex(height)]) == receipts, height
            if height:
                fields = rlp(bytes.fromhex(expected["extraData"][2:])); assert len(fields[4]) == len(fields[6]) >= 4
        for node in self.nodes: self.stop(node)
        for node in self.nodes:
            args = ["--genesis", self.genesis, "--chain-dir", node["chain"]]
            assert self.cli(current, "status", *args)["schema_version"] == 6
            self.cli(current, "audit", *args)
        self.record("five databases match the reader on every block and receipt and audit offline", lastComparedBlock=target, comparedDatabases=6, transactionCount=1, comparison="all canonical RPC block fields and complete receipts; per-node certificate bytes and raw size may differ; certificates audited separately")

        stale, fresh = [self.root / name for name in ["stale.backup", "current.backup"]]
        self.admin(0, "backup", "--out", stale); self.grant(0, "parked")
        self.admin(0, "backup", "--out", fresh); self.stop(self.actors["signer0"])
        args = [str(current), "signer", "restore", *map(str, self.signer_paths(0))]
        rejected = subprocess.run([*args, "--backup", str(stale)], capture_output=True, timeout=30)
        assert rejected.returncode != 0
        original_primary = self.primary[0]
        self.primary[0] = self.root / "s0-restored"
        self.cli(current, "signer", "restore", *self.signer_paths(0), "--backup", fresh)
        self.serve(0, "restored")
        for i in range(5): self.start_node(i, suffix="after-recovery")
        self.until(lambda: min(self.head(n) for n in self.nodes) >= target + 3)
        self.until(lambda: self.head(self.reader) >= target + 3)
        for node in self.nodes: self.stop(node)
        self.stop(self.reader)
        for node in [*self.nodes, self.reader]:
            self.cli(current, "audit", "--genesis", self.genesis, "--chain-dir", node["chain"])
        self.record("retained anchor rejects stale backup, restores a new primary and resumes five-validator finality", restoredPrimary=True, originalPrimaryRetained=original_primary.exists(), resumedThroughBlock=target + 3, postRecoveryAuditedDatabases=6)
        if self.args.previous:
            result = subprocess.run([str(self.args.previous), "status", "--genesis", str(self.genesis), "--chain-dir", str(self.nodes[0]["chain"])], capture_output=True, timeout=30)
            assert result.returncode != 0
        self.report["previousClientRejectsNewProfile"] = bool(self.args.previous)
        self.report["capabilities"] = self.cli(current, "capabilities")["post_quantum"]
        self.report["passed"] = True

    def finish(self):
        # Stop consumers while their signing authorities remain available.
        for name, actor in self.actors.items():
            if (name.startswith("validator") or name == "reader") and "running" in actor:
                self.stop(actor)
        super().finish()
        sockets = [self.root / ("s%d/control.sock" % i) for i in range(5)]
        sockets.append(self.root / "s0-restored/control.sock")
        self.report["allOwnedSignerSocketsRemoved"] = all(not s.exists() for s in sockets)
        self.report["passed"] = self.report["passed"] and self.report["allOwnedSignerSocketsRemoved"]
        self.args.output.write_text(json.dumps(self.report, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/shieldbft-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/hybrid-consensus-local.json"))
    args = parser.parse_args(); args.history_window = None
    for name in ["current", "previous", "fixture"]:
        if getattr(args, name): setattr(args, name, getattr(args, name).resolve(strict=True))
    check = HybridConsensusCheck(args)
    try: check.run()
    except Exception as error:
        check.report["error"] = str(error); raise
    finally: check.finish()
    if not check.report["passed"]: raise RuntimeError("hybrid consensus acceptance or owned-service cleanup failed")
    print("PASS five local hybrid validators, independent signers, round changes and recovery", flush=True)


if __name__ == "__main__": main()
