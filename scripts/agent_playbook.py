#!/usr/bin/env python3
"""Validate, replay, and promote Lore agent playbooks.

Promotion is evidence-gated. It never weakens Lore contracts.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from datetime import date
from pathlib import Path

SCHEMA_VERSION = 1
KNOWN_SIGNATURES = {
    "compile_error",
    "test_failure",
    "false_edge",
    "missing_edge",
    "determinism_drift",
    "contract_mismatch",
    "provenance_mismatch",
    "empty_call_graph",
    "flake_suspect",
    "unknown_failure",
}
FROZEN_CONTRACT_MARKERS = [
    "semanticunit",
    "edge {id,from,to,kind}",
    "graph_hash contract",
    "docs/json.md",
    "schema_version bump",
    "frozen contract",
]
REQUIRED = [
    "schema_version",
    "id",
    "title",
    "signature",
    "trigger",
    "diagnosis",
    "action",
    "verification",
    "evidence",
    "human_boundary",
]


def load_json(path: Path) -> dict:
    with path.open("r", encoding="utf-8-sig") as f:
        return json.load(f)


def fail(msg: str) -> int:
    print(f"PROMOTION_REJECTED: {msg}", file=sys.stderr)
    return 2


def validate(pb: dict) -> list[str]:
    errs: list[str] = []
    for k in REQUIRED:
        if k not in pb:
            errs.append(f"missing field: {k}")
    if pb.get("schema_version") != SCHEMA_VERSION:
        errs.append(f"schema_version must be {SCHEMA_VERSION}")
    sig = pb.get("signature")
    if sig not in KNOWN_SIGNATURES:
        errs.append(f"unknown signature: {sig}")
    if sig == "unknown_failure":
        errs.append("unknown_failure cannot be promoted")
    verification = pb.get("verification", {})
    cmds = verification.get("commands", [])
    if not isinstance(cmds, list) or not cmds or not all(isinstance(c, str) and c.strip() for c in cmds):
        errs.append("verification.commands must be non-empty string list")
    hb = pb.get("human_boundary", {})
    if not isinstance(hb.get("touches_frozen_contract"), bool):
        errs.append("human_boundary.touches_frozen_contract must be boolean")
    evidence = pb.get("evidence", {})
    for k in ["before", "after", "gate_log"]:
        v = evidence.get(k)
        if not isinstance(v, str) or not v.strip():
            errs.append(f"evidence.{k} must be non-empty string")
    return errs


def touches_frozen_contract(pb: dict) -> bool:
    hb = pb.get("human_boundary", {})
    if hb.get("touches_frozen_contract") is True:
        return True
    # Heuristic: look only at intent/diagnosis/action/title; verification gates
    # may legitimately mention lore-ci/lore-gate without touching frozen contracts.
    scan = {
        "title": pb.get("title"),
        "diagnosis": pb.get("diagnosis"),
        "action": pb.get("action"),
        "trigger": pb.get("trigger"),
    }
    blob = json.dumps(scan, ensure_ascii=False).lower()
    return any(m in blob for m in FROZEN_CONTRACT_MARKERS)


def check_human_boundary(pb: dict) -> list[str]:
    if not touches_frozen_contract(pb):
        return []
    hb = pb.get("human_boundary", {})
    errs = []
    if hb.get("touches_frozen_contract") is not True:
        errs.append("candidate touches frozen contract markers; set human_boundary.touches_frozen_contract=true")
    if not hb.get("approved_by"):
        errs.append("frozen contract touch requires human_boundary.approved_by")
    if not hb.get("approval_reference"):
        errs.append("frozen contract touch requires human_boundary.approval_reference")
    return errs


def run_commands(commands: list[str], cwd: Path) -> tuple[bool, list[dict]]:
    results = []
    ok = True
    for cmd in commands:
        proc = subprocess.run(cmd, cwd=str(cwd), shell=True, text=True, capture_output=True)
        results.append({
            "command": cmd,
            "exit_code": proc.returncode,
            "stdout_tail": proc.stdout[-2000:],
            "stderr_tail": proc.stderr[-2000:],
        })
        if proc.returncode != 0:
            ok = False
            break
    return ok, results


def cmd_validate(args: argparse.Namespace) -> int:
    pb = load_json(Path(args.playbook))
    errs = validate(pb) + check_human_boundary(pb)
    if errs:
        for e in errs:
            print(f"INVALID: {e}", file=sys.stderr)
        return 2
    print("VALID")
    return 0


def check_evidence_paths(pb: dict, cwd: Path) -> list[str]:
    errs = []
    evidence = pb.get("evidence", {})
    for k in ["before", "after", "gate_log"]:
        v = evidence.get(k)
        if not isinstance(v, str) or not v.strip():
            errs.append(f"evidence.{k} must be non-empty string")
            continue
        path = Path(v)
        if not path.is_absolute():
            path = cwd / path
        if not path.exists():
            errs.append(f"evidence.{k} missing: {path}")
    return errs


def cmd_replay(args: argparse.Namespace) -> int:
    pb = load_json(Path(args.playbook))
    cwd = Path(args.cwd)
    errs = validate(pb) + check_evidence_paths(pb, cwd)
    if errs:
        for e in errs:
            print(f"INVALID: {e}", file=sys.stderr)
        return 2
    cmds = pb["verification"]["commands"]
    ok, results = run_commands(cmds, cwd)
    out = {"ok": ok, "results": results}
    json.dump(out, sys.stdout, ensure_ascii=False)
    sys.stdout.write("\n")
    return 0 if ok else 3


def cmd_promote(args: argparse.Namespace) -> int:
    pb = load_json(Path(args.playbook))
    cwd = Path(args.cwd)
    errs = validate(pb) + check_human_boundary(pb) + check_evidence_paths(pb, cwd)
    if errs:
        for e in errs:
            print(f"INVALID: {e}", file=sys.stderr)
        return 2

    gates = args.gate or ["bash scripts/lore-ci.sh"]
    ok, gate_results = run_commands(gates, Path(args.cwd))
    if not ok:
        json.dump({"ok": False, "gate_results": gate_results}, sys.stderr, ensure_ascii=False)
        sys.stderr.write("\n")
        return fail("required gates failed")

    replay_ok, replay_results = run_commands(pb["verification"]["commands"], Path(args.cwd))
    if not replay_ok:
        json.dump({"ok": False, "replay_results": replay_results}, sys.stderr, ensure_ascii=False)
        sys.stderr.write("\n")
        return fail("verification replay failed")

    promotion = pb.setdefault("promotion", {})
    promotion["status"] = "verified"
    promotion["verified_at"] = date.today().isoformat()
    promotion["verified_by"] = args.verified_by
    promotion["gate_results"] = gate_results
    promotion["replay_results"] = replay_results

    out = Path(args.out) if args.out else Path(args.playbook)
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8", newline="\n") as f:
        json.dump(pb, f, ensure_ascii=False, indent=2)
        f.write("\n")
    print(str(out))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)

    pv = sub.add_parser("validate")
    pv.add_argument("playbook")
    pv.set_defaults(func=cmd_validate)

    pr = sub.add_parser("replay")
    pr.add_argument("playbook")
    pr.add_argument("--cwd", default=".")
    pr.set_defaults(func=cmd_replay)

    pp = sub.add_parser("promote")
    pp.add_argument("playbook")
    pp.add_argument("--cwd", default=".")
    pp.add_argument("--out")
    pp.add_argument("--verified-by", default="agent-gate")
    pp.add_argument("--gate", action="append", help="Required gate command; repeatable")
    pp.set_defaults(func=cmd_promote)

    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
