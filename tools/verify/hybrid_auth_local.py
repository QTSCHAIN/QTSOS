#!/usr/bin/env python3
"""Exercise offline hybrid authentication and unchanged legacy admission on loopback chain 188868."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess

from branding_compatibility import Check


def witness_fields(path):
    """Read canonical framing independently of the Rust decoder; do not verify cryptography here."""
    raw = path.read_bytes()
    assert raw[:8] == b"QTSHA001"
    assert struct.unpack(">HH", raw[8:12]) == (1, 1)
    # Prefix through chain, version, height, round, purpose, signer, key epoch and expiry.
    offset = 8 + 2 + 2 + 32 + 8 + 4 + 8 + 8 + 1 + 20 + 8 + 8
    size = struct.unpack(">I", raw[offset:offset + 4])[0]
    offset += 4
    payload = raw[offset:offset + size]
    offset += size
    length = raw[offset]
    offset += 1
    classical = raw[offset:offset + length]
    pq = raw[offset + length:]
    assert len(pq) == 3309 and length in (0, 65)
    return payload, classical


class HybridCheck(Check):
    def rejected(self, *args):
        result = subprocess.run([str(self.args.current), *map(str, args)],
                                capture_output=True, timeout=30)
        assert result.returncode != 0, result.stdout.decode()
        return result.stderr.decode()

    def run(self):
        current = self.args.current
        caps = self.cli(current, "capabilities")
        self.report["format"] = "QTSOS_HYBRID_AUTH_LOCAL_V1"
        self.report["binarySha256"] = hashlib.sha256(current.read_bytes()).hexdigest()
        assert caps["post_quantum"]["algorithm_implemented"] is True
        assert caps["post_quantum"]["hybrid_verification"] is True
        for name in ["network_activation", "p2p_sidecars"]:
            assert caps["post_quantum"][name] is False
        assert caps["post_quantum"]["consensus_enforcement"] is True
        assert caps["post_quantum"]["independent_signer_integration"] is True
        assert caps["post_quantum_implemented"] is False
        assert caps["storage"]["bonsai_import_tools"] is False
        fixture = self.root / "fixture"
        subprocess.run([str(self.args.fixture), str(fixture)], check=True, capture_output=True)
        self.genesis = fixture / "genesis.json"
        assert json.loads(self.genesis.read_text())["config"]["chainId"] == 188868
        self.password = self.root / "password"
        self.password.write_text("public-local-hybrid-test-password\n")
        self.password.chmod(0o600)
        self.keystore = self.root / "classical.json"
        self.cli(current, "wallet", "import", "--private-key-file", fixture / "besu-test-key",
                 "--keystore", self.keystore, "--password-file", self.password)
        old_key, new_key = self.root / "pq-old.json", self.root / "pq-new.json"
        for key in [old_key, new_key]:
            result = self.cli(current, "auth", "keygen", "--pq-keystore", key,
                              "--pq-password-file", self.password)
            assert result["privateKeyPrinted"] is False
        empty = self.root / "registry-empty.json"
        r0 = self.cli(current, "auth", "init-registry", "--genesis", self.genesis, "--out", empty)
        snapshot1 = self.root / "registry-1.json"
        cert1 = self.root / "binding-1.json"
        self.cli(current, "auth", "bind", "--registry", empty, "--registry-hash", r0["registryHash"],
                 "--pq-keystore", old_key, "--pq-password-file", self.password,
                 "--wallet-keystore", self.keystore, "--wallet-password-file", self.password,
                 "--epoch", 1, "--effective-height", 0, "--out", cert1)
        r1 = self.cli(current, "auth", "apply-binding", "--registry", empty,
                      "--registry-hash", r0["registryHash"], "--binding", cert1,
                      "--registered-at", 0, "--out", snapshot1)
        original_snapshot = snapshot1.read_bytes()
        self.record("encrypted ML-DSA keys and owner-authorized enrollment form a pinned local registry",
                    registryHash=r1["registryHash"], bindings=r1["bindings"], chainAnchored=False)
        def sign(registry, digest, key, out, start=0):
            return self.cli(current, "auth", "sign", "--registry", registry, "--registry-hash", digest,
                "--pq-keystore", key, "--pq-password-file", self.password,
                "--purpose", "transaction", "--payload", fixture / "tx0.hex", "--hex-payload",
                "--from-height", start, "--valid-until", 1000, "--out", out)
        def verify(registry, digest, witness, at, purpose="transaction", round_number=0):
            return ["auth", "verify", "--registry", registry, "--registry-hash", digest,
                    "--envelope", witness, "--at-height", at, "--purpose", purpose,
                    "--round", round_number]
        witness = self.root / "transaction.qha"
        signed = sign(snapshot1, r1["registryHash"], old_key, witness)
        assert self.cli(current, *verify(snapshot1, r1["registryHash"], witness, 1))["verified"]
        raw = bytes.fromhex((fixture / "tx0.hex").read_text().strip()[2:])
        assert witness_fields(witness) == (raw, b"")
        inspected = self.cli(current, "auth", "inspect", "--envelope", witness)
        assert inspected["pqVerified"] is False
        self.rejected(*verify(snapshot1, r0["registryHash"], witness, 1))
        self.rejected(*verify(snapshot1, r1["registryHash"], witness, 1001))
        self.rejected(*verify(snapshot1, r1["registryHash"], witness, 1, purpose="commit"))
        corrupt = self.root / "corrupt.qha"
        data = bytearray(witness.read_bytes()); data[-1] ^= 1; corrupt.write_bytes(data)
        self.rejected(*verify(snapshot1, r1["registryHash"], corrupt, 1))
        stripped = self.root / "stripped.qha"; stripped.write_bytes(witness.read_bytes()[:-3309])
        self.rejected(*verify(snapshot1, r1["registryHash"], stripped, 1))
        self.record("detached transaction bytes are preserved and stripped or tampered witnesses fail",
                    transactionHash=signed["authorization"]["transaction_hash"], payloadBytes=len(raw), envelopeBytes=witness.stat().st_size)
        consensus = self.root / "commit.qha"
        self.cli(current, "auth", "sign", "--registry", snapshot1, "--registry-hash", r1["registryHash"],
                 "--pq-keystore", old_key, "--pq-password-file", self.password,
                 "--purpose", "commit", "--payload", fixture / "consensus-preimage.rlp",
                 "--classical-signature", fixture / "consensus-seal.hex", "--from-height", 1,
                 "--out", consensus)
        self.cli(current, *verify(snapshot1, r1["registryHash"], consensus, 1, "commit"))
        self.rejected(*verify(snapshot1, r1["registryHash"], consensus, 1, "prepare"))
        self.rejected(*verify(snapshot1, r1["registryHash"], consensus, 1, "commit", 1))
        assert witness_fields(consensus) == ((fixture / "consensus-preimage.rlp").read_bytes(),
                                            bytes.fromhex((fixture / "consensus-seal.hex").read_text()[2:]))
        self.record("original classical commit preimage and seal remain unchanged in a phase-bound witness")
        cert2 = self.root / "binding-2.json"; snapshot2 = self.root / "registry-2.json"
        bind_args = ["auth", "bind", "--registry", snapshot1, "--registry-hash", r1["registryHash"],
                     "--pq-keystore", new_key, "--pq-password-file", self.password,
                     "--wallet-keystore", self.keystore, "--wallet-password-file", self.password,
                     "--epoch", 2, "--effective-height", 20, "--out", cert2]
        self.rejected(*bind_args)
        self.cli(current, *bind_args, "--previous-keystore", old_key, "--previous-password-file", self.password)
        r2 = self.cli(current, "auth", "apply-binding", "--registry", snapshot1,
                      "--registry-hash", r1["registryHash"], "--binding", cert2,
                      "--registered-at", 10, "--out", snapshot2)
        self.cli(current, *verify(snapshot2, r2["registryHash"], witness, 19))
        self.rejected(*verify(snapshot2, r2["registryHash"], witness, 20))
        self.rejected(*verify(snapshot1, r2["registryHash"], witness, 19))
        new_witness = self.root / "new-transaction.qha"
        sign(snapshot2, r2["registryHash"], new_key, new_witness, 20)
        assert self.cli(current, *verify(snapshot2, r2["registryHash"], new_witness, 20))["authorization"]["key_epoch"] == 2
        assert snapshot1.read_bytes() == original_snapshot
        self.record("prior-key-approved rotation preserves history and caller-pinned digest rejects rollback",
                    oldValidThrough=19, newEffectiveHeight=20, registryHash=r2["registryHash"])
        actor = self.start("legacy-compatible-validator", current, "hybrid-legacy-validator", validator=True)
        tx_hash = self.rpc(actor, "eth_sendRawTransaction", [(fixture / "tx0.hex").read_text().strip()])
        receipt = self.until(lambda: self.rpc(actor, "eth_getTransactionReceipt", [tx_hash]))
        assert receipt["status"] == "0x1" and tx_hash == signed["authorization"]["transaction_hash"]
        at = int(receipt["blockNumber"], 16)
        self.cli(current, *verify(snapshot1, r1["registryHash"], witness, at))
        self.stop(actor)
        chain_args = ["--genesis", self.genesis, "--chain-dir", actor["chain"]]
        current_status = self.cli(current, "status", *chain_args)
        self.cli(current, "audit", *chain_args)
        if self.args.previous:
            assert self.cli(self.args.previous, "status", *chain_args) == current_status
            self.cli(self.args.previous, "audit", *chain_args)
        self.record("unactivated legacy chain still executes the exact original transaction and old executable audits it",
                    transactionHash=tx_hash, block=receipt["blockNumber"], witnessEnforcedByNode=False,
                    previousClientDatabaseCompatible=bool(self.args.previous))
        self.report["capabilities"] = caps["post_quantum"]
        self.report["passed"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--current", type=Path, default=Path("target/release/qtsos"))
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--fixture", type=Path, default=Path("target/release/examples/interop-fixture"))
    parser.add_argument("--output", type=Path, default=Path("docs/test-results/hybrid-auth-local.json"))
    args = parser.parse_args(); args.history_window = None
    for name in ["current", "previous", "fixture"]:
        if getattr(args, name): setattr(args, name, getattr(args, name).resolve(strict=True))
    check = HybridCheck(args)
    try:
        check.run()
    except Exception as error:
        check.report["error"] = str(error)
        raise
    finally:
        check.finish()
    if not check.report["passed"]: raise RuntimeError("hybrid authentication or owned-service cleanup failed")
    print("PASS local hybrid authentication, legacy compatibility and cleanup", flush=True)


if __name__ == "__main__": main()
