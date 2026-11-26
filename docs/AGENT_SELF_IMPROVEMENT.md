# Agent Self-Improvement (Safe)

This document defines the Lore agent-team self-improvement loop. The goal is
not model self-training. The goal is evidence-backed operational improvement:
agents repair failures, record what worked, replay it, and promote only proven
playbooks.

## Contract

- **Deterministic gates decide.** An agent never self-grades success.
- **Evidence before promotion.** A playbook is stored only after pass.
- **No silent contract drift.** Frozen Lore contracts require human approval.
- **No invented edges.** Proof-or-silence remains absolute.

## 1. Failure Signature

Every failed attempt is classified into a stable signature before retry or
memory promotion.

Schema (`scripts/agent_failure_signature.py` output):

```json
{
  "schema_version": 1,
  "signature": "compile_error|test_failure|false_edge|missing_edge|determinism_drift|contract_mismatch|provenance_mismatch|empty_call_graph|flake_suspect|unknown_failure",
  "confidence": "high|medium|low",
  "evidence": ["..."],
  "gates": ["..."],
  "next_action": "..."
}
```

Rules:

- Signatures are derived from command output, scan/provenance/evidence deltas,
  and gate results.
- `flake_suspect` requires isolation/replay evidence; do not patch product code
  first.
- Unknown failures remain `unknown_failure`; they block playbook promotion.

## 2. Verified Playbook

A playbook records a repair pattern that has already passed verification.

Location: `.lore/agent/playbooks/<id>.json`

Required fields:

```json
{
  "schema_version": 1,
  "id": "pbk-...",
  "title": "...",
  "signature": "test_failure",
  "trigger": {"summary": "...", "evidence": ["..."]},
  "diagnosis": "...",
  "action": ["..."],
  "verification": {
    "commands": ["cargo test ..."],
    "replay_fixture": "path/or/id",
    "expected": {"gates_pass": true}
  },
  "evidence": {
    "before": "...",
    "after": "...",
    "gate_log": "..."
  },
  "human_boundary": {
    "touches_frozen_contract": false,
    "approved_by": null
  },
  "promotion": {
    "status": "verified",
    "verified_at": "2026-11-26",
    "verified_by": "agent-gate"
  }
}
```

Rules:

- Playbooks are append-only by ID; superseding creates a new playbook.
- No playbook is promoted from model confidence alone.
- Playbook actions must be deterministic and scoped.

## 3. Replay

Before promotion, replay the playbook against its declared fixture/regression.

Replay checks:

- The failure signature is reproduced or the regression fixture is present.
- The declared verification commands pass.
- Determinism-sensitive cases compare normalized outputs or hashes as declared.
- Replay artifacts are written under `.lore/agent/state/` (ignored runtime).

A replay failure blocks promotion and marks the candidate as `rejected`.

## 4. Promotion Gate

`scripts/agent_playbook.py promote` accepts a candidate playbook only when:

- Schema is valid and required fields are present.
- Signature is known and not `unknown_failure`.
- Verification commands passed in the current run.
- Required gates pass (`scripts/lore-ci.sh` or declared subset, recorded).
- No invariant regression: `edges_without_basis==0`, no false edges in declared
  fixtures, determinism/parity checks pass when applicable.
- Evidence paths/artifacts exist.
- Human boundary is satisfied.

Promotion output is a verified playbook JSON with `promotion.status=verified`.

## 5. Human Boundary

Automatic promotion is forbidden when a candidate touches frozen/public
contracts, including:

- `SemanticUnit` frozen 8-field shape.
- `Edge {id,from,to,kind}` frozen shape.
- `graph_hash` semantics or inclusion rules.
- `docs/JSON.md` contract/source-of-truth behavior.
- `schema_version` bumps or compatibility rules.
- Gate semantics in `scripts/lore-ci.sh` / `scripts/lore-gate.sh` that weaken
  proof requirements.

Such candidates require:

```json
"human_boundary": {
  "touches_frozen_contract": true,
  "approved_by": "<human>",
  "approval_reference": "<issue/pr/note>"
}
```

Without explicit human approval, promotion exits non-zero.

## Runtime Layout

- `.lore/agent/playbooks/` - verified promoted playbooks; may be committed.
- `.lore/agent/state/` - runtime attempts, logs, replay artifacts; ignored.
- `scripts/agent_failure_signature.py` - classify failure logs.
- `scripts/agent_playbook.py` - validate, replay, promote playbooks.
- `scripts/agent-gate.sh` - run gates and emit machine-readable verdict.

## Invariants

- Promotion never weakens gates.
- Promotion never bypasses human boundary.
- Replay artifacts are disposable; verified playbooks are auditable.
- Self-improvement may change playbooks/docs/scripts, but not frozen Lore
  analysis contracts without human approval.
