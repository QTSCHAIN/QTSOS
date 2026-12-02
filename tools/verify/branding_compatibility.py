#!/usr/bin/env python3
"""Verify compatible client upgrades using public keys and loopback-only nodes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time
import urllib.request


class Check:
    def __init__(self, args):
        self.args = args
        self.root = Path(tempfile.mkdtemp(prefix="qtsos-shieldbft-", dir="/private/tmp"))
        self.processes = []
        self.ports = set()
        self.actors = {}
        self.report = {
            "format": ("QTSOS_STATE_HISTORY_COMPATIBILITY_V1" if args.history_window
                       else "QTSOS_SHIELDBFT_BRANDING_COMPATIBILITY_V1"),
            "historyWindow": args.history_window,
            "scope": "local-only chain 188868; public test keys; no production peers",
            "workDirectory": str(self.root),
            "cases": [],
            "passed": False,
        }

    def cli(self, binary, *args):
        result = subprocess.run([str(binary), *map(str, args)], capture_output=True, timeout=30)
        if result.returncode:
            raise RuntimeError(result.stderr.decode())
        return json.loads(result.stdout)

    def until(self, fn, timeout=40):
        end = time.monotonic() + timeout
        last = None
        while time.monotonic() < end:
            try:
                result = fn()
                if result:
                    return result
            except (OSError, ValueError, RuntimeError) as error:
                last = str(error)
            time.sleep(0.1)
        raise RuntimeError("local condition timed out: " + str(last))

    def port(self):
        while True:
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                port = listener.getsockname()[1]
            if port not in self.ports:
                self.ports.add(port)
                return port

    def start(self, name, binary, phase, peer=None, validator=False, legacy=False):
        if name not in self.actors:
            self.actors[name] = {
                "http": self.port(), "p2p": self.port(),
                "chain": self.root / (name + "-chain"),
                "node": self.root / (name + "-network"),
            }
        actor = self.actors[name]
        argv = [str(binary), "run", "--genesis", str(self.genesis),
                "--chain-dir", str(actor["chain"]), "--node-dir", str(actor["node"]),
                "--network-id", "188868", "--p2p-listen", "127.0.0.1:" + str(actor["p2p"]),
                "--http-listen", "127.0.0.1:" + str(actor["http"]), "--run-seconds", "180"]
        if peer:
            if "@127.0.0.1:" not in peer:
                raise ValueError("only loopback P2P peers are allowed")
            argv += ["--peer", peer]
        if validator:
            argv += ["--validator-keystore", str(self.keystore),
                     "--validator-password-file", str(self.password),
                     "--qbft-vote-rpc" if legacy else "--shieldbft-vote-rpc"]
        stdout = self.root / (phase + ".stdout")
        stderr = self.root / (phase + ".stderr")
        with stdout.open("wb") as out, stderr.open("wb") as err:
            process = subprocess.Popen(argv, stdout=out, stderr=err)
        item = {"phase": phase, "pid": process.pid, "process": process,
                "stdout": str(stdout), "stderr": str(stderr)}
        self.processes.append(item)
        actor["running"] = item
        def ready():
            if process.poll() is not None:
                raise RuntimeError(phase + " exited: " + stderr.read_text())
            return json.loads(stdout.read_text())
        actor["startup"] = self.until(ready)
        assert actor["startup"]["validator_signing"] == validator
        return actor

    def stop(self, actor):
        item = actor["running"]
        process = item["process"]
        if process.poll() is None:
            process.send_signal(signal.SIGTERM)
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
                item["forcedKill"] = True
        item["exitCode"] = process.returncode

    def rpc(self, actor, method, params=None):
        request = urllib.request.Request("http://127.0.0.1:" + str(actor["http"]),
            data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method,
                             "params": params or []}).encode(),
            headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=3) as response:
            body = json.load(response)
        if "error" in body:
            raise RuntimeError(str(body["error"]))
        return body["result"]

    def head(self, actor):
        return int(self.rpc(actor, "eth_blockNumber"), 16)

    def record(self, name, **evidence):
        self.report["cases"].append({"name": name, "passed": True, **evidence})
        print("PASS", name, flush=True)

    def run(self):
        previous, current = self.args.previous, self.args.current
        old_caps = self.cli(previous, "capabilities")
        new_caps = self.cli(current, "capabilities")
        assert old_caps["consensus"] in {"QBFT", "ShieldBFT"}
        assert new_caps["consensus"] == "ShieldBFT"
        assert new_caps["storage"]["bonsai_import_tools"] is False
        assert not new_caps["post_quantum_implemented"]
        self.report["binaries"] = {
            label: {"sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                    "consensus": caps["consensus"]}
            for label, path, caps in [("previous", previous, old_caps),
                                     ("current", current, new_caps)]}
        fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(fixture)], check=True, capture_output=True)
        self.genesis = fixture / "genesis.json"
        assert json.loads(self.genesis.read_text())["config"]["chainId"] == 188868
        self.password = self.root / "password"
        self.password.write_text("public-local-branding-test-password\n")
        self.password.chmod(0o600)
        self.keystore = self.root / "validator.json"
        wallet = self.cli(previous, "wallet", "import",
            "--private-key-file", fixture / "besu-test-key",
            "--keystore", self.keystore, "--password-file", self.password)
        validator = self.start("validator", previous, "previous-validator",
                               validator=True, legacy=True)
        self.until(lambda: self.head(validator) >= 2)
        reader = self.start("current-reader", current, "current-reader",
                            peer=validator["startup"]["enode"])
        raw0 = (fixture / "tx0.hex").read_text().strip()
        tx0 = self.rpc(validator, "eth_sendRawTransaction", [raw0])
        receipt0 = self.until(lambda: self.rpc(reader, "eth_getTransactionReceipt", [tx0]))
        assert receipt0["status"] == "0x1"
        url = "http://127.0.0.1:" + str(validator["http"])
        def command(name, subcommand, *args):
            return self.cli(current, name, subcommand, "--rpc", url, *args)
        assert command("shieldbft", "validators") == command("qbft", "validators")
        address = wallet["address"]
        command("shieldbft", "vote", "--address", address, "--action", "add")
        assert command("shieldbft", "pending-votes") == command("qbft", "pending-votes")
        command("qbft", "discard-vote", "--address", address)
        assert command("shieldbft", "pending-votes") == {}
        self.record("new reader validates previous-client blocks and legacy vote RPC",
                    transaction=tx0, receiptBlock=receipt0["blockNumber"])
        self.stop(validator)
        old_info = self.cli(previous, "status", "--genesis", self.genesis,
                            "--chain-dir", validator["chain"])
        journal = validator["node"] / "qbft-journal"
        assert (journal / "CURRENT").is_file()
        self.report["initialHead"] = old_info["head"]
        if self.args.history_window:
            policy = self.cli(current, "state-history", "--genesis", self.genesis,
                              "--chain-dir", validator["chain"], "--window", self.args.history_window)
            assert policy["storageVersion"] == 3
            rejected = subprocess.run([str(previous), "status", "--genesis", str(self.genesis),
                                       "--chain-dir", str(validator["chain"])], capture_output=True, timeout=30)
            assert rejected.returncode != 0 and b"unknown QTSOS database format/version" in rejected.stderr
            assert self.cli(current, "state-history", "--genesis", self.genesis,
                            "--chain-dir", validator["chain"]) == policy
            self.record("opt-in history rejects legacy writers before mutation", policy=policy)
        validator = self.start("validator", current, "shieldbft-validator", validator=True)
        self.until(lambda: self.head(validator) >= old_info["head"]["number"] + 2)
        old_reader = self.start("previous-reader", previous, "previous-reader",
                                peer=validator["startup"]["enode"])
        tx1 = self.rpc(validator, "eth_sendRawTransaction",
                      [(fixture / "tx1.hex").read_text().strip()])
        receipt1 = self.until(lambda: self.rpc(old_reader, "eth_getTransactionReceipt", [tx1]))
        assert receipt1["status"] == "0x1"
        self.until(lambda: self.rpc(reader, "eth_getTransactionReceipt", [tx1]))
        self.stop(validator)
        frozen = self.cli(current, "status", "--genesis", self.genesis,
                          "--chain-dir", validator["chain"])
        height = frozen["head"]["number"]
        if self.args.history_window:
            policy = self.cli(current, "state-history", "--genesis", self.genesis,
                              "--chain-dir", validator["chain"])
            assert policy["windowBlocks"] == self.args.history_window
            assert policy["availableStates"] >= 2
            pruned = self.cli(current, "prune-state", "--genesis", self.genesis,
                              "--chain-dir", validator["chain"])
            assert pruned["stateHistory"] == policy
            for number in range(policy["earliestAvailableBlock"], height + 1):
                self.cli(current, "account", "--genesis", self.genesis,
                         "--chain-dir", validator["chain"], "--address", wallet["address"], "--block", number)
            self.cli(current, "state-history", "--genesis", self.genesis,
                     "--chain-dir", validator["chain"], "--window", 1)
            frozen = self.cli(current, "status", "--genesis", self.genesis,
                              "--chain-dir", validator["chain"])
            assert frozen["schema_version"] == 2
            self.record("retained roots survive pruning; explicit downgrade preserves head and journal",
                        retainedPolicy=policy, height=height)
        for replica in [reader, old_reader]:
            self.until(lambda replica=replica: self.head(replica) == height)
            assert self.rpc(replica, "eth_getTransactionReceipt", [tx1]) == receipt1
        for number in range(height + 1):
            a = self.rpc(reader, "eth_getBlockByNumber", [hex(number), False])
            b = self.rpc(old_reader, "eth_getBlockByNumber", [hex(number), False])
            for field in ["hash", "parentHash", "stateRoot", "transactionsRoot",
                          "receiptsRoot", "gasUsed", "logsBloom", "transactions"]:
                assert a[field] == b[field], (number, field)
        self.stop(reader)
        self.stop(old_reader)
        for actor in [validator, reader, old_reader]:
            before = self.cli(previous, "status", "--genesis", self.genesis,
                              "--chain-dir", actor["chain"])
            after = self.cli(current, "status", "--genesis", self.genesis,
                             "--chain-dir", actor["chain"])
            assert before == after == frozen
            for binary in [previous, current]:
                self.cli(binary, "audit", "--genesis", self.genesis,
                         "--chain-dir", actor["chain"])
        self.record("same database and signing journal reopen; cross-version P2P and execution agree",
                    throughBlock=height, frozenHead=frozen["head"],
                    blockComparisons=height + 1, frozenDatabases=3, auditRuns=6)
        log = Path(validator["running"]["stderr"]).read_text()
        assert "ShieldBFT quorum" in log and "QBFT" not in log
        validator = self.start("validator", previous, "previous-rollback",
                               validator=True, legacy=True)
        self.until(lambda: self.head(validator) >= height + 2)
        self.stop(validator)
        before = self.cli(previous, "status", "--genesis", self.genesis,
                          "--chain-dir", validator["chain"])
        after = self.cli(current, "status", "--genesis", self.genesis,
                         "--chain-dir", validator["chain"])
        assert before == after
        self.record("previous client resumes current-client database and signing journal",
                    finalHead=after["head"], legacyJournalPathRetained=True)
        self.report["passed"] = True

    def finish(self):
        for actor in self.actors.values():
            if "running" in actor:
                self.stop(actor)
        processes = [{k: v for k, v in item.items() if k != "process"}
                     for item in self.processes]
        self.report["processes"] = processes
        self.report["allOwnedProcessesExited"] = all(
            p["process"].poll() is not None for p in self.processes)
        closed = []
        for port in sorted(self.ports):
            with socket.socket() as connection:
                connection.settimeout(0.2)
                closed.append(connection.connect_ex(("127.0.0.1", port)) != 0)
        self.report["allOwnedPortsClosed"] = all(closed)
        self.report["ports"] = sorted(self.ports)
        self.report["passed"] = (self.report["passed"]
            and self.report["allOwnedProcessesExited"] and self.report["allOwnedPortsClosed"]
            and all(p.get("exitCode") == 0 and not p.get("forcedKill") for p in processes))
        self.args.output.parent.mkdir(parents=True, exist_ok=True)
        self.args.output.write_text(json.dumps(self.report, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--previous", type=Path, required=True)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/interop-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/shieldbft-branding-local.json"))
    parser.add_argument("--history-window", type=int, choices=range(2, 100001), metavar="2..100000")
    args = parser.parse_args()
    for name in ["previous", "current", "fixture"]:
        setattr(args, name, getattr(args, name).resolve(strict=True))
    check = Check(args)
    try:
        check.run()
    except Exception as error:
        check.report["error"] = str(error)
        raise
    finally:
        check.finish()
    if not check.report["passed"]:
        raise RuntimeError("local cleanup or compatibility checks failed")
    print("PASS all local compatibility and cleanup checks", flush=True)


if __name__ == "__main__":
    main()
