#!/usr/bin/env python3
"""Deterministic unit tests for the agent governance sidecar.

These are part of the CI contract: scripts/agent-contract.sh runs them.
No network, no randomness from the product; all fixtures are temp dirs.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("agent_playbook", SCRIPTS / "agent_playbook.py")
assert spec and spec.loader
ap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ap)


def git(root: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-c", "user.name=test", "-c", "user.email=t@example.invalid",
                           *args], cwd=str(root), text=True, capture_output=True)


def base_playbook(pid: str = "pbk-test") -> dict:
    return {
        "schema_version": 1,
        "id": pid,
        "title": "test",
        "signature": "compile_error",
        "trigger": {"summary": "test", "evidence": []},
        "diagnosis": "test",
        "action": ["test"],
        "verification": {"commands": ["python --version"], "replay_fixture": "n/a",
                         "expected": {"gates_pass": True}},
        "evidence": {"before": "before.log", "after": "after.log", "gate_log": "gate.json"},
        "human_boundary": {"touches_frozen_contract": False, "approved_by": None,
                           "approval_reference": None},
    }


def init_repo(root: Path) -> None:
    git(root, "init", "-q")
    (root / "docs").mkdir(parents=True, exist_ok=True)
    (root / "docs" / "JSON.md").write_text("schema_version: 1\n", encoding="utf-8")
    (root / ".lore" / "agent" / "playbooks").mkdir(parents=True, exist_ok=True)
    git(root, "add", ".")
    git(root, "commit", "-qm", "init")


class SafeArgvTests(unittest.TestCase):
    def test_plain_command_accepted(self):
        ok, argv = ap.safe_argv("bash scripts/lore-ci.sh")
        self.assertTrue(ok)
        self.assertEqual(argv, ["bash", "scripts/lore-ci.sh"])

    def test_shell_metacharacters_rejected(self):
        for cmd in ("echo a && echo b", "echo a; echo b", "echo x > out", "echo $HOME",
                    "echo `id`", "echo a | echo b"):
            with self.subTest(cmd=cmd):
                ok, _ = ap.safe_argv(cmd)
                self.assertFalse(ok)

    def test_run_commands_rejects_unsafe_without_executing(self):
        with tempfile.TemporaryDirectory() as td:
            marker = Path(td) / "marker"
            ok, results = ap.run_commands([f"echo x > {marker.as_posix()}"], Path(td))
            self.assertFalse(ok)
            self.assertEqual(results[0]["exit_code"], 127)
            self.assertFalse(marker.exists(), "unsafe command must not be executed")

    def test_validate_rejects_unsafe_verification_command(self):
        pb = base_playbook()
        pb["verification"]["commands"] = ["echo a && echo b"]
        self.assertTrue(any("unsafe verification command" in e for e in ap.validate(pb)))


class FrozenDiffTests(unittest.TestCase):
    def test_detects_frozen_path_modification(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            (root / "docs" / "JSON.md").write_text("schema_version: 2\n", encoding="utf-8")
            touched, reasons = ap.frozen_from_diff(root)
            self.assertTrue(touched)
            self.assertTrue(any("frozen path modified" in r for r in reasons))

    def test_clean_tree_is_not_frozen(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            touched, _ = ap.frozen_from_diff(root)
            self.assertFalse(touched)

    def test_added_frozen_token_detected_outside_frozen_path(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            (root / "notes.txt").write_text("mention graph_hash here\n", encoding="utf-8")
            git(root, "add", "notes.txt")
            git(root, "commit", "-qm", "notes")
            (root / "notes.txt").write_text("mention graph_hash here\nplus utc::now\n", encoding="utf-8")
            touched, reasons = ap.frozen_from_diff(root)
            self.assertTrue(touched)
            self.assertTrue(any("frozen token added" in r for r in reasons))


class HumanBoundaryTests(unittest.TestCase):
    def test_self_attested_frozen_touch_is_rejected(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            pb = base_playbook()
            pb["human_boundary"].update({
                "touches_frozen_contract": True,
                "approved_by": "agent",
                "approval_reference": "self",
            })
            errs = ap.check_approval(root, pb)
            self.assertTrue(any("approval file" in e for e in errs))

    def test_untracked_approval_is_rejected(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            pb = base_playbook()
            pb["human_boundary"].update({
                "touches_frozen_contract": True,
                "approved_by": "operator",
                "approval_reference": "issue-42",
            })
            candidate = {k: v for k, v in pb.items() if k != "promotion"}
            approval = {
                "schema_version": 1,
                "playbook_id": pb["id"],
                "playbook_sha256": ap.canonical_hash(candidate),
                "approved_by": "operator",
                "approval_reference": "issue-42",
                "touches_frozen_contract": True,
                "prev": "0" * 64,
            }
            approval["chain"] = ap.chain_hash(approval)
            path = ap.approval_path(root, pb)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(approval), encoding="utf-8")
            errs = ap.check_approval(root, pb)
            self.assertTrue(any("git-tracked" in e for e in errs))

    def test_tracked_approval_with_valid_chain_is_accepted(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            pb = base_playbook()
            pb["human_boundary"].update({
                "touches_frozen_contract": True,
                "approved_by": "operator",
                "approval_reference": "issue-42",
            })
            candidate = {k: v for k, v in pb.items() if k != "promotion"}
            approval = {
                "schema_version": 1,
                "playbook_id": pb["id"],
                "playbook_sha256": ap.canonical_hash(candidate),
                "approved_by": "operator",
                "approval_reference": "issue-42",
                "touches_frozen_contract": True,
                "prev": "0" * 64,
            }
            approval["chain"] = ap.chain_hash(approval)
            path = ap.approval_path(root, pb)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(approval), encoding="utf-8")
            git(root, "add", ".lore/agent/approvals")
            git(root, "commit", "-qm", "approval")
            self.assertEqual(ap.check_approval(root, pb), [])

    def test_tampered_playbook_breaks_approval_hash(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            pb = base_playbook()
            pb["human_boundary"].update({
                "touches_frozen_contract": True,
                "approved_by": "operator",
                "approval_reference": "issue-42",
            })
            candidate = {k: v for k, v in pb.items() if k != "promotion"}
            approval = {
                "schema_version": 1,
                "playbook_id": pb["id"],
                "playbook_sha256": ap.canonical_hash(candidate),
                "approved_by": "operator",
                "approval_reference": "issue-42",
                "touches_frozen_contract": True,
                "prev": "0" * 64,
            }
            approval["chain"] = ap.chain_hash(approval)
            path = ap.approval_path(root, pb)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(approval), encoding="utf-8")
            git(root, "add", ".lore/agent/approvals")
            git(root, "commit", "-qm", "approval")
            pb["action"] = ["different action"]
            errs = ap.check_approval(root, pb)
            self.assertTrue(any("playbook_sha256" in e for e in errs))


class ContractCheckTests(unittest.TestCase):
    def test_untracked_verified_playbook_fails_ci_check(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            pb = base_playbook()
            pb["promotion"] = {
                "status": "verified",
                "gate_results": [{"command": ap.MANDATORY_GATES[0], "exit_code": 0}],
            }
            path = root / ".lore" / "agent" / "playbooks" / "example.json"
            path.write_text(json.dumps(pb), encoding="utf-8")
            args = argparse.Namespace(cwd=str(root))
            self.assertEqual(ap.cmd_check_contract(args), 1)

    def test_tracked_verified_playbook_with_gate_result_passes(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            init_repo(root)
            pb = base_playbook()
            pb["promotion"] = {
                "status": "verified",
                "gate_results": [{"command": ap.MANDATORY_GATES[0], "exit_code": 0}],
            }
            path = root / ".lore" / "agent" / "playbooks" / "example.json"
            path.write_text(json.dumps(pb), encoding="utf-8")
            git(root, "add", ".lore/agent/playbooks/example.json")
            git(root, "commit", "-qm", "playbook")
            args = argparse.Namespace(cwd=str(root))
            self.assertEqual(ap.cmd_check_contract(args), 0)


class AppendOnlyTests(unittest.TestCase):
    def test_verified_playbook_cannot_be_overwritten(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            path = Path(td) / "pb.json"
            path.write_text(json.dumps({"promotion": {"status": "verified"}}), encoding="utf-8")
            args = argparse.Namespace(
                playbook=str(path), cwd=str(root), out=str(path),
                verified_by="agent-gate", gate=[],
            )
            self.assertEqual(ap.cmd_promote(args), 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
