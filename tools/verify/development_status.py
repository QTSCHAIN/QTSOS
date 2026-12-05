#!/usr/bin/env python3
"""Render/check the scoped development inventory against tracked evidence and the RPC catalog."""
import argparse
from collections import Counter
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def render():
    status = json.loads((ROOT / "docs/development-status.json").read_text())
    matrix = json.loads((ROOT / "crates/node/src/rpc-compatibility.json").read_text())
    methods = {m["method"]: m for m in matrix["methods"]}
    counts = Counter(m["status"] for m in methods.values())
    disabled = status["intentionallyDisabledRpc"]
    assert all(methods[name]["status"] == "unsupported" for name in disabled)
    assert len(status["workItems"]) == len({item["id"] for item in status["workItems"]})
    lines = ["# QTSOS Development Inventory", "", "As of " + status["asOf"] + ". " + status["scope"], "",
             "Generated from `docs/development-status.json` and the runtime RPC catalog by `tools/verify/development_status.py`.", "",
             "This is a scoped engineering backlog, not an exhaustive feature count or a completion percentage. Reserved interfaces do not count as implementations; earlier local acceptance does not establish production readiness.", "",
             "## RPC coverage", "",
             f"The catalog contains {len(methods)} methods: {counts['supported']} supported, {counts['partial']} partial, {counts['conditional']} conditional, and {counts['unsupported']} unsupported.", "",
             "Unsupported methods: " + ", ".join("`" + n + "`" for n, m in methods.items() if m["status"] == "unsupported") + ".", "",
             "Intentionally disabled node-custody endpoints: " + ", ".join("`" + n + "`" for n in disabled) + ". " + status["custodyPolicy"], "",
             "See the [RPC matrix](rpc-compatibility.md) for each method's parameters, limits and semantics. A supported count is not a conformance score for the entire Ethereum API.", "",
             "## Implemented foundation", ""]
    for item in status["implementedFoundation"]:
        lines.append("- " + item)
    lines.extend(["", "## Remaining work", ""])
    totals = Counter(item["status"] for item in status["workItems"])
    lines.append(str(len(status["workItems"])) + " scoped work items: " + "; ".join(f"{n} {s}" for s, n in sorted(totals.items())) + ".")
    lines.extend(["", "`not_implemented` means the named feature is absent; `partial` means an existing implementation has explicit missing scope; `reserved` means only the interface exists; `decision_required` needs protocol/product rules; `not_verified` is a validation gap; `deferred` is outside the current authorization.", "",
                  "| ID / Priority | Area / Status | Gap and next acceptance | Evidence |",
                  "| --- | --- | --- | --- |"])
    for item in status["workItems"]:
        assert item["status"] in {"not_implemented", "partial", "reserved", "decision_required", "not_verified", "deferred"}
        links = []
        for path in item["evidence"]:
            assert (ROOT / path).is_file(), path
            links.append("[" + path + "](../" + path + ")")
        fields = [item["id"] + " / " + item["priority"], item["area"] + " / `" + item["status"] + "`",
                  item["gap"] + " Next: " + item["nextAcceptance"], ", ".join(links)]
        lines.append("| " + " | ".join(f.replace("|", "\\|").replace("\n", " ") for f in fields) + " |")
    lines.extend(["", "## Recommended implementation order", ""])
    for i, text in enumerate(status["nextOrder"], 1):
        lines.append(str(i) + ". " + text)
    lines.extend(["", "## Current increment", "", status["currentIncrement"], "",
                  "Current validation: [current increment report](test-results/" + status.get("currentValidation", "access-list-validation.json") + "). Prior local takeover evidence is historical; it must not be relabeled as a run of the latest binary.", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    expected = render()
    output = ROOT / "docs/development-status.md"
    if args.check:
        if not output.exists() or output.read_text() != expected:
            raise SystemExit("Development inventory is stale; run tools/verify/development_status.py")
        print("PASS development inventory matches scoped evidence and runtime RPC counts")
    else:
        output.write_text(expected)
