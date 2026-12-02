#!/usr/bin/env python3
"""Own one non-validator QTSOS process, track a fixed peer head and stop before disk exhaustion."""
import argparse
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import threading
import time

from differential import Rpc, save


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--genesis", type=Path, required=True)
    parser.add_argument("--chain-dir", type=Path, required=True)
    parser.add_argument("--node-dir", type=Path, required=True)
    parser.add_argument("--peer", action="append", required=True)
    parser.add_argument("--network-id", type=int, default=88868)
    parser.add_argument("--p2p-port", type=int, default=31305)
    parser.add_argument("--rpc-port", type=int, default=18547)
    parser.add_argument("--reserve-disk-mib", type=int, default=4096)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--target", type=int)
    parser.add_argument("--stall-seconds", type=int, default=300)
    parser.add_argument("--prune-state", action="store_true", help="Keep current state trie nodes, retaining all blocks/receipts")
    args = parser.parse_args()
    if args.reserve_disk_mib < 1024 or args.stall_seconds < 60 or args.target is not None and args.target < 0:
        raise ValueError("Invalid disk reserve or target")
    args.report.parent.mkdir(parents=True, exist_ok=True)
    report = {"format": "QTSOS_NATIVE_HISTORY_SYNC_V1", "state": "starting", "target": args.target,
              "targetHash": None, "targetReached": False, "rpcDifferentialComplete": False,
              "validatorSigning": False, "submittedTransactions": 0, "statePruning": args.prune_state,
              "verification": "Every new block goes through QBFT and execution-root verification before commit"}
    previous_identity = None
    if args.report.exists():
        old = json.loads(args.report.read_text())
        if old.get("format") != report["format"]:
            raise ValueError("Unknown report format")
        if "genesisHash" in old:
            previous_identity = (old["chainId"], old["genesisHash"])
        if args.target is None:
            report["target"] = old.get("target")
            report["targetHash"] = old.get("targetHash")
    disk_path = args.chain_dir.resolve()
    while not disk_path.exists():
        disk_path = disk_path.parent
    free = shutil.disk_usage(disk_path).free
    if free < args.reserve_disk_mib * 1024 * 1024:
        raise RuntimeError("Disk free space is already below the configured reserve")
    command = [str(args.binary.resolve()), "run", "--genesis", str(args.genesis.resolve()),
               "--chain-dir", str(args.chain_dir.resolve()), "--node-dir", str(args.node_dir.resolve()),
               "--network-id", str(args.network_id), "--p2p-listen", f"127.0.0.1:{args.p2p_port}",
               "--http-listen", f"127.0.0.1:{args.rpc_port}"]
    if args.prune_state:
        command.append("--prune-state")
    for peer in args.peer:
        command.extend(["--peer", peer])
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    ready = threading.Event()
    startup = {}
    # Skip routine per-block console lines; retain diagnostics with a bounded disk footprint.
    log = args.report.with_suffix(".log")
    def drain(stream, diagnostics):
        prefix = ""
        with log.open("a") if diagnostics else open(args.report.with_suffix(".startup.json"), "w") as file:
            for line in stream:
                if diagnostics and line.startswith("QTSOS imported #"):
                    continue
                if diagnostics and file.tell() > 1024 * 1024:
                    file.seek(0)
                    file.truncate()
                file.write(line)
                file.flush()
                if not diagnostics and not ready.is_set() and len(prefix) < 16384:
                    prefix += line
                    try:
                        value = json.loads(prefix)
                    except ValueError:
                        continue
                    if value.get("client") == "QTSOS" and value.get("http") == f"127.0.0.1:{args.rpc_port}":
                        startup.update(value)
                        ready.set()
    readers = [threading.Thread(target=drain, args=(process.stdout, False), daemon=True),
               threading.Thread(target=drain, args=(process.stderr, True), daemon=True)]
    for reader in readers:
        reader.start()
    rpc = Rpc(f"http://127.0.0.1:{args.rpc_port}")
    started = time.monotonic()
    last_height, last_time, last_progress, last_rpc_success = None, started, started, started
    result = 1
    try:
        while True:
            if process.poll() is not None:
                raise RuntimeError(f"Owned QTSOS process exited with code {process.returncode}; see diagnostic log")
            if not ready.wait(timeout=0.1):
                if time.monotonic() - started > 90:
                    raise RuntimeError("Owned QTSOS process did not become ready")
                continue
            free = shutil.disk_usage(disk_path).free
            report["freeDiskMiB"] = free // (1024 * 1024)
            if free < args.reserve_disk_mib * 1024 * 1024:
                report["state"] = "disk_reserve_reached"
                save(args.report, report)
                print("Stopped at disk reserve; persisted progress is resumable", flush=True)
                break
            try:
                status = rpc.call("qtsos_status", [])
            except Exception:
                if time.monotonic() - last_rpc_success > 90:
                    raise RuntimeError("Local QTSOS RPC unavailable for more than 90 seconds") from None
                time.sleep(1)
                continue
            last_rpc_success = time.monotonic()
            if process.poll() is not None:
                raise RuntimeError("Owned QTSOS process exited during status query")
            if status.get("enode") != startup.get("enode"):
                raise RuntimeError("Local RPC identity does not belong to the owned QTSOS process")
            head = status["chain"]["head"]
            if "genesisHash" not in report:
                genesis = rpc.call("eth_getBlockByNumber", ["0x0", False])
                if previous_identity is not None and previous_identity != (status["chain"]["chain_id"], genesis["hash"]):
                    raise RuntimeError("Resume report belongs to a different chain")
                report["genesisHash"] = genesis["hash"]
                report["chainId"] = status["chain"]["chain_id"]
                report["startingHeight"] = head["number"]
            if report["target"] is None:
                peers = [peer for peer in status["peers"] if peer.get("best_number") is not None]
                if peers:
                    best = max(peers, key=lambda peer: peer["best_number"])
                    report["target"], report["targetHash"] = best["best_number"], best["best_hash"]
            now = time.monotonic()
            if last_height is None or head["number"] > last_height:
                last_progress = now
            elif now - last_progress > args.stall_seconds:
                raise RuntimeError("No verified progress within stall budget; inspect diagnostics before resuming")
            report.update({"state": "syncing", "head": head, "accounts": status["chain"]["account_count"],
                           "peers": len(status["peers"]), "elapsedSeconds": round(now - started, 1),
                           "updatedAtUnix": int(time.time()), "ownedProcessPid": process.pid})
            if last_height is not None:
                report["recentBlocksPerSecond"] = round((head["number"] - last_height) / max(now - last_time, 0.001), 1)
            last_height, last_time = head["number"], now
            save(args.report, report)
            target_text = report["target"] if report["target"] is not None else "unknown"
            print(f"Verified {head['number']} / {target_text} | {report.get('recentBlocksPerSecond', 0)} blocks/s | free {report['freeDiskMiB']} MiB", flush=True)
            if report["target"] is not None and head["number"] >= report["target"]:
                block = rpc.call("eth_getBlockByNumber", [hex(report["target"]), False])
                if report["targetHash"] is not None and block["hash"] != report["targetHash"]:
                    raise RuntimeError("Verified local target hash differs from captured peer head")
                report.update({"state": "target_reached", "targetReached": True, "targetHash": block["hash"], "targetStateRoot": block["stateRoot"]})
                save(args.report, report)
                result = 0
                break
            time.sleep(10)
    except KeyboardInterrupt:
        report["state"] = "interrupted"
        save(args.report, report)
        raise
    except Exception as error:
        report["state"] = "failed"
        report["error"] = str(error)
        save(args.report, report)
        raise
    finally:
        if process.poll() is None:
            process.send_signal(signal.SIGINT)
            try:
                process.wait(timeout=60)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=30)
        for reader in readers:
            reader.join(timeout=5)
    return result


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
    except Exception as error:
        print(f"History sync failed: {error}", file=sys.stderr)
        sys.exit(1)
