#!/usr/bin/env python3
"""Classify Lore agent failures into stable signatures.

Usage:
  python scripts/agent_failure_signature.py --log path/to/log.txt --json
  python scripts/agent_failure_signature.py --log - --json < log.txt
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

try:
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
except Exception:
    pass

SIGNATURES = [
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
]


def load_text(path: str) -> str:
    if path == "-":
        return sys.stdin.read()
    return Path(path).read_text(encoding="utf-8-sig", errors="replace")


def has(pattern: str, text: str) -> bool:
    return re.search(pattern, text, re.IGNORECASE | re.MULTILINE) is not None


def classify(text: str) -> dict:
    evidence: list[str] = []
    checks: list[tuple[str, str, str, str]] = [
        (
            "empty_call_graph",
            r"no Calls edges|empty call graph|calls_edges\D*0\b",
            "high",
            "Reproduce scan; inspect candidate discovery before changing resolution.",
        ),
        (
            "provenance_mismatch",
            r"edges_without_basis|no declared basis|unexplainable edges|no provenance block|refusing to pass an unauditable scan",
            "high",
            "Inspect call_evidence/provenance emission; do not accept edges without basis.",
        ),
        (
            "determinism_drift",
            r"determin|byte-for-byte|graph_hash.*changed|cache.*parity|same output with/without cache",
            "high",
            "Compare normalized outputs/hashes; isolate ordering, hashing, or cache-key drift.",
        ),
        (
            "false_edge",
            r"false edge|invented edge|must not add edges|edge_added.*true.*unexpected|no_false_edges",
            "high",
            "Add/confirm adversarial regression; make resolution more conservative.",
        ),
        (
            "missing_edge",
            r"expected .*edge|missing edge|should be syntax-proven|edge_added.*false.*expected true",
            "medium",
            "Confirm proof is syntax-explicit; add fail-first regression before patch.",
        ),
        (
            "contract_mismatch",
            r"schema_version|docs/JSON\.md|frozen|graph_hash contract|SemanticUnit|Edge \{id,from,to,kind\}|contract mismatch",
            "high",
            "Stop and require human boundary if frozen contract is touched; otherwise restore contract.",
        ),
        (
            "compile_error",
            r"\berror\[E\d+\]|could not compile|Compilation failed|aborting due to \d+ previous error",
            "high",
            "Fix compile error minimally; rerun targeted test before full gates.",
        ),
        (
            "test_failure",
            r"test result: FAILED|failures:\n| panicked at |assertion `|expected .* got",
            "high",
            "Reproduce failing test, patch minimally, rerun targeted test then gates.",
        ),
        (
            "flake_suspect",
            r"flaky|intermittent|timed out|timeout|non-deterministic failure",
            "low",
            "Replay in isolation before patching; capture environment and command evidence.",
        ),
    ]

    for sig, pat, confidence, next_action in checks:
        m = re.search(pat, text, re.IGNORECASE | re.MULTILINE)
        if m:
            start = max(0, m.start() - 60)
            end = min(len(text), m.end() + 120)
            snippet = re.sub(r"\s+", " ", text[start:end]).strip()
            evidence.append(snippet)
            return {
                "schema_version": 1,
                "signature": sig,
                "confidence": confidence,
                "evidence": evidence,
                "gates": ["scripts/lore-ci.sh"],
                "next_action": next_action,
            }

    tail = re.sub(r"\s+", " ", text[-240:]).strip()
    if tail:
        evidence.append(tail)
    return {
        "schema_version": 1,
        "signature": "unknown_failure",
        "confidence": "low",
        "evidence": evidence,
        "gates": ["scripts/lore-ci.sh"],
        "next_action": "Capture full logs and reproduce; do not promote playbooks.",
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--log", required=True, help="Log file path, or - for stdin")
    ap.add_argument("--json", action="store_true", help="Emit JSON")
    args = ap.parse_args()
    text = load_text(args.log)
    result = classify(text)
    if args.json:
        json.dump(result, sys.stdout, ensure_ascii=False)
        sys.stdout.write("\n")
    else:
        print(f"signature={result['signature']} confidence={result['confidence']}")
        for e in result["evidence"]:
            print(f"evidence={e}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
