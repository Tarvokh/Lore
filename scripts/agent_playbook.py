#!/usr/bin/env python3
"""Validate, replay, and promote Lore agent playbooks.

Promotion is evidence-gated and CI-enforced. The mandatory gate cannot be
replaced by a caller flag; frozen-contract approvals must be git-tracked
attestations, not self-attested JSON fields.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import shlex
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

# Mandatory gates. --gate may ADD gates but can never replace these.
MANDATORY_GATES = ("bash scripts/lore-ci.sh",)

# Paths whose modification is a frozen-contract touch by construction.
FROZEN_PATHS = (
    "lore-ir/src/semantic_unit.rs",
    "lore-ir/src/graph.rs",
    "lore-ir/src/types.rs",
    "lore-ir/src/reason.rs",
    "lore-ir/src/memory.rs",
    "docs/JSON.md",
    "scripts/lore-ci.sh",
    "scripts/lore-gate.sh",
    "scripts/agent_playbook.py",
)

# Added-line tokens that are contract-relevant regardless of file path.
FROZEN_ADDED_TOKENS = (
    "utc::now",
    "systemtime::now",
    "instant::now",
    "rand::",
    "process::id",
    "schema_version",
    "graph_hash",
    "semanticunit",
    "edges_without_basis",
    "shell=true",
)

# Tokens that must never be interpreted as a shell program.
SHELL_META = {"&&", "||", ";", "|", ">", "<", "$", "`", "\n"}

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


def canonical_bytes(obj: object) -> bytes:
    return json.dumps(obj, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def canonical_hash(obj: object) -> str:
    return hashlib.sha256(canonical_bytes(obj)).hexdigest()


def chain_hash(payload: dict) -> str:
    return canonical_hash(payload)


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
    else:
        for c in cmds:
            if not safe_argv(c)[0]:
                errs.append(f"unsafe verification command (no shell metacharacters allowed): {c}")
    hb = pb.get("human_boundary", {})
    if not isinstance(hb.get("touches_frozen_contract"), bool):
        errs.append("human_boundary.touches_frozen_contract must be boolean")
    evidence = pb.get("evidence", {})
    for k in ["before", "after", "gate_log"]:
        v = evidence.get(k)
        if not isinstance(v, str) or not v.strip():
            errs.append(f"evidence.{k} must be non-empty string")
    return errs


def safe_argv(command: str) -> tuple[bool, list[str]]:
    """Split a command into argv without invoking a shell.

    Returns (False, []) when the command contains shell control syntax or
    cannot be tokenised. Commands are executed with shell=False.
    """
    if not isinstance(command, str) or not command.strip():
        return False, []
    try:
        argv = shlex.split(command)
    except ValueError:
        return False, []
    if not argv:
        return False, []
    for token in argv:
        if token in SHELL_META or any(meta in token for meta in ("&&", "||", ";", "|", "`", "\n")):
            return False, []
        if token.startswith("$"):
            return False, []
        if token.startswith(">") or token.startswith("<"):
            return False, []
    return True, argv


def frozen_from_diff(root: Path) -> tuple[bool, list[str]]:
    """Inspect the actual git diff, not just playbook prose.

    Returns (touched, reasons). If git cannot be consulted, the result is
    conservatively True so that approval is required.
    """
    reasons: list[str] = []
    try:
        diffs = []
        for args in (["diff", "--no-ext-diff", "--unified=0", "HEAD", "--"],
                     ["diff", "--no-ext-diff", "--unified=0", "--cached", "--"]):
            proc = subprocess.run(["git", *args], cwd=str(root), text=True,
                                  capture_output=True)
            if proc.returncode != 0:
                return True, ["git diff unavailable; requiring approval conservatively"]
            diffs.append(proc.stdout)
    except (OSError, subprocess.SubprocessError):
        return True, ["git unavailable; requiring approval conservatively"]

    for diff in diffs:
        for line in diff.splitlines():
            lowered = line.lower()
            if line.startswith("+++ b/"):
                path = line[6:].strip()
                if path in FROZEN_PATHS:
                    reasons.append(f"frozen path modified: {path}")
                continue
            if line.startswith("+") and not line.startswith("+++"):
                for token in FROZEN_ADDED_TOKENS:
                    if token in lowered:
                        reasons.append(f"frozen token added: {token}")
    return bool(reasons), reasons


def touches_frozen_contract(pb: dict) -> bool:
    hb = pb.get("human_boundary", {})
    return hb.get("touches_frozen_contract") is True


def approval_path(root: Path, pb: dict) -> Path:
    return root / ".lore" / "agent" / "approvals" / f"{pb.get('id', 'unknown')}.json"


def is_git_tracked(root: Path, rel_path: str) -> bool:
    try:
        proc = subprocess.run(["git", "ls-files", "--error-unmatch", rel_path],
                              cwd=str(root), text=True, capture_output=True)
        return proc.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def check_approval(root: Path, pb: dict) -> list[str]:
    """A frozen-touch playbook needs a git-tracked, hash-chained approval."""
    hb = pb.get("human_boundary", {})
    errs: list[str] = []
    if hb.get("touches_frozen_contract") is not True:
        errs.append("candidate touches frozen contract; set touches_frozen_contract=true")
    if not isinstance(hb.get("approved_by"), str) or not hb["approved_by"].strip():
        errs.append("frozen contract touch requires non-empty human_boundary.approved_by")
    if not isinstance(hb.get("approval_reference"), str) or not hb["approval_reference"].strip():
        errs.append("frozen contract touch requires non-empty human_boundary.approval_reference")

    path = approval_path(root, pb)
    rel = path.relative_to(root).as_posix()
    if not path.is_file():
        errs.append(f"frozen contract touch requires approval file: {rel}")
        return errs
    if not is_git_tracked(root, rel):
        errs.append(f"approval file must be git-tracked (human review boundary): {rel}")
        return errs
    try:
        approval = load_json(path)
    except (OSError, ValueError) as exc:
        errs.append(f"unreadable approval file {rel}: {exc}")
        return errs

    if approval.get("schema_version") != SCHEMA_VERSION:
        errs.append(f"approval schema_version must be {SCHEMA_VERSION}")
    if approval.get("playbook_id") != pb.get("id"):
        errs.append("approval.playbook_id does not match playbook id")
    # The approval binds the exact candidate bytes before promotion metadata.
    candidate = {k: v for k, v in pb.items() if k != "promotion"}
    if approval.get("playbook_sha256") != canonical_hash(candidate):
        errs.append("approval.playbook_sha256 does not match candidate playbook")
    if approval.get("approved_by") != hb.get("approved_by"):
        errs.append("approval.approved_by does not match human_boundary.approved_by")
    if approval.get("approval_reference") != hb.get("approval_reference"):
        errs.append("approval.approval_reference does not match human_boundary.approval_reference")

    prev = approval.get("prev")
    if not isinstance(prev, str) or not re.fullmatch(r"[0-9a-f]{64}", prev):
        errs.append("approval.prev must be a 64-hex digest")
    else:
        payload = {k: v for k, v in approval.items() if k != "chain"}
        if approval.get("chain") != chain_hash(payload):
            errs.append("approval.chain hash mismatch")
    return errs


def check_human_boundary(root: Path, pb: dict, diff_frozen: bool | None = None) -> list[str]:
    if diff_frozen is None:
        diff_frozen, _ = frozen_from_diff(root)
    if not touches_frozen_contract(pb) and not diff_frozen:
        return []
    return check_approval(root, pb)


def run_commands(commands: list[str], cwd: Path) -> tuple[bool, list[dict]]:
    results: list[dict] = []
    ok = True
    for cmd in commands:
        safe, argv = safe_argv(cmd)
        if not safe:
            results.append({"command": cmd, "exit_code": 127,
                            "stdout_tail": "", "stderr_tail": "unsafe command rejected (shell=False)"})
            return False, results
        try:
            proc = subprocess.run(argv, cwd=str(cwd), text=True, capture_output=True,
                                  shell=False)
            exit_code = proc.returncode
            out, err = proc.stdout, proc.stderr
        except OSError as exc:
            exit_code, out, err = 127, "", str(exc)
        results.append({
            "command": cmd,
            "argv": argv,
            "exit_code": exit_code,
            "stdout_tail": out[-2000:],
            "stderr_tail": err[-2000:],
        })
        if exit_code != 0:
            return False, results
    return ok, results


def check_evidence_paths(pb: dict, cwd: Path) -> list[str]:
    errs: list[str] = []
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


def cmd_validate(args: argparse.Namespace) -> int:
    pb = load_json(Path(args.playbook))
    root = Path(args.cwd)
    diff_frozen, _ = frozen_from_diff(root)
    errs = validate(pb) + check_human_boundary(root, pb, diff_frozen)
    if errs:
        for e in errs:
            print(f"INVALID: {e}", file=sys.stderr)
        return 2
    print("VALID")
    return 0


def cmd_replay(args: argparse.Namespace) -> int:
    pb = load_json(Path(args.playbook))
    cwd = Path(args.cwd)
    errs = validate(pb) + check_evidence_paths(pb, cwd)
    if errs:
        for e in errs:
            print(f"INVALID: {e}", file=sys.stderr)
        return 2
    ok, results = run_commands(pb["verification"]["commands"], cwd)
    json.dump({"ok": ok, "results": results}, sys.stdout, ensure_ascii=False)
    sys.stdout.write("\n")
    return 0 if ok else 3


def cmd_promote(args: argparse.Namespace) -> int:
    pb = load_json(Path(args.playbook))
    cwd = Path(args.cwd)
    out = Path(args.out) if args.out else Path(args.playbook)

    if out.is_file():
        existing = load_json(out)
        if existing.get("promotion", {}).get("status") == "verified":
            return fail("append-only: verified playbook cannot be overwritten; use a new id")

    diff_frozen, diff_reasons = frozen_from_diff(cwd)
    errs = validate(pb) + check_human_boundary(cwd, pb, diff_frozen) + check_evidence_paths(pb, cwd)
    if errs:
        for e in errs:
            print(f"INVALID: {e}", file=sys.stderr)
        return 2

    # --gate is additive only. The mandatory gate is always executed.
    gates = list(MANDATORY_GATES) + list(args.gate or [])
    ok, gate_results = run_commands(gates, cwd)
    if not ok:
        json.dump({"ok": False, "gate_results": gate_results}, sys.stderr, ensure_ascii=False)
        sys.stderr.write("\n")
        return fail("mandatory gates failed")

    replay_ok, replay_results = run_commands(pb["verification"]["commands"], cwd)
    if not replay_ok:
        json.dump({"ok": False, "replay_results": replay_results}, sys.stderr, ensure_ascii=False)
        sys.stderr.write("\n")
        return fail("verification replay failed")

    promotion = pb.setdefault("promotion", {})
    promotion["status"] = "verified"
    promotion["verified_at"] = date.today().isoformat()
    promotion["verified_by"] = args.verified_by
    promotion["mandatory_gates"] = list(MANDATORY_GATES)
    promotion["gate_results"] = gate_results
    promotion["replay_results"] = replay_results
    promotion["diff_frozen_contract"] = diff_frozen
    promotion["diff_reasons"] = diff_reasons

    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8", newline="\n") as f:
        json.dump(pb, f, ensure_ascii=False, indent=2)
        f.write("\n")
    print(str(out))
    return 0


def cmd_check_contract(args: argparse.Namespace) -> int:
    """CI-facing check: every verified playbook must satisfy the real boundary."""
    root = Path(args.cwd)
    playbooks_dir = root / ".lore" / "agent" / "playbooks"
    errs: list[str] = []
    checked = 0
    if playbooks_dir.is_dir():
        for path in sorted(playbooks_dir.glob("*.json")):
            try:
                pb = load_json(path)
            except (OSError, ValueError) as exc:
                errs.append(f"{path.name}: unreadable: {exc}")
                continue
            if "signature" not in pb:
                # schema.json and other non-playbook files may live here.
                continue
            errs.extend(f"{path.name}: {e}" for e in validate(pb))
            promo = pb.get("promotion", {})
            if promo.get("status") != "verified":
                continue
            checked += 1
            rel = path.relative_to(root).as_posix()
            if not is_git_tracked(root, rel):
                errs.append(f"{rel}: verified playbook must be git-tracked")
            gates = promo.get("gate_results") or []
            mandatory_ok = any(
                g.get("command") == MANDATORY_GATES[0] and g.get("exit_code") == 0
                for g in gates if isinstance(g, dict)
            )
            if not mandatory_ok:
                errs.append(f"{rel}: no passing mandatory gate result for {MANDATORY_GATES[0]}")
            if touches_frozen_contract(pb):
                errs.extend(f"{rel}: {e}" for e in check_approval(root, pb))

    verdict = {"schema_version": SCHEMA_VERSION, "verified_playbooks": checked,
               "ok": not errs, "errors": errs}
    json.dump(verdict, sys.stdout, ensure_ascii=False, indent=2)
    sys.stdout.write("\n")
    return 0 if not errs else 1


def main() -> int:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)

    pv = sub.add_parser("validate")
    pv.add_argument("playbook")
    pv.add_argument("--cwd", default=".")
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
    pp.add_argument("--gate", action="append", default=[],
                    help="Additional gate command; repeatable. Never replaces mandatory gates.")
    pp.set_defaults(func=cmd_promote)

    pc = sub.add_parser("check-contract")
    pc.add_argument("--cwd", default=".")
    pc.set_defaults(func=cmd_check_contract)

    args = ap.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
