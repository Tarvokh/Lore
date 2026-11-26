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
- **The mandatory gate `bash scripts/lore-ci.sh` passes.** `--gate` is additive
  only; it can never replace or suppress the mandatory gate.
- Verification commands pass in the current run. Commands are executed as
  `argv` with `shell=False`; shell metacharacters (`&&`, `;`, `|`, `>`, `$`,
  backticks) are rejected rather than interpreted.
- No invariant regression: `edges_without_basis==0`, no false edges in declared
  fixtures, determinism/parity checks pass when applicable.
- Evidence paths/artifacts exist.
- Human boundary is satisfied.
- The playbook is not already verified (append-only by id; superseding uses a
  new id).

Promotion output is a verified playbook JSON with `promotion.status=verified`,
the mandatory gate list, and recorded gate/replay results.

## 5. Human Boundary

Automatic promotion is forbidden when a candidate touches frozen/public
contracts. Detection is **not** a prose heuristic: `promote` inspects the actual
`git diff` (working tree and staged). A touch is detected when a frozen path is
modified or a frozen token is added on an added line. Frozen paths include:

- `lore-ir/src/{semantic_unit,graph,types,reason,memory}.rs`
- `docs/JSON.md`
- `scripts/lore-ci.sh`, `scripts/lore-gate.sh`, `scripts/agent_playbook.py`

Frozen tokens include `schema_version`, `graph_hash`, `SemanticUnit`,
`edges_without_basis`, `Utc::now`, `SystemTime::now`, `rand::`, `process::id`,
and `shell=True`. If `git` cannot be consulted, the result is conservatively
"frozen" and approval is required.

Such candidates require a **git-tracked** approval file at
`.lore/agent/approvals/<playbook-id>.json`:

```json
{
  "schema_version": 1,
  "playbook_id": "pbk-...",
  "playbook_sha256": "<canonical hash of candidate without promotion>",
  "approved_by": "<human>",
  "approval_reference": "<issue/pr/note>",
  "touches_frozen_contract": true,
  "prev": "<64 hex chars>",
  "chain": "<sha256 over every other field>"
}
```

The playbook must declare the matching `human_boundary`:

```json
"human_boundary": {
  "touches_frozen_contract": true,
  "approved_by": "<human>",
  "approval_reference": "<issue/pr/note>"
}
```

The approval binds the exact candidate bytes; any later edit invalidates the
hash. `chain` is a deterministic hash chain (`prev` is the prior approval's
`chain`, or 64 zeroes for the first entry). **This is git-tracked attestation,
not cryptographic identity verification** — its force comes from the file
having to pass human review to enter the repository, not from a signature.

## 6. CI Enforcement

The sidecar is no longer merely voluntary. `scripts/lore-ci.sh` calls
`scripts/agent-contract.sh`, which runs:

- `scripts/test_agent_sidecar.py` (deterministic unit tests for argv safety,
  diff detection, approval hash/chain, append-only, and the CI check).
- `scripts/agent_playbook.py check-contract --cwd <root>`.

`check-contract` fails CI when a verified playbook is untracked, lacks a
passing mandatory gate record, or declares a frozen touch without a valid
tracked approval. Without this, promotion would be a self-service ceremony;
with it, the boundary is an CI invariant for anything that enters the tree.

## Runtime Layout

- `.lore/agent/playbooks/` - candidate/verified playbooks; verified ones must
  be git-tracked for CI to accept them.
- `.lore/agent/approvals/` - git-tracked human approvals for frozen touches.
- `.lore/agent/state/` - runtime attempts, logs, replay artifacts; ignored.
- `scripts/agent_failure_signature.py` - classify failure logs.
- `scripts/agent_playbook.py` - validate, replay, promote, check-contract.
- `scripts/agent-gate.sh` - run gates and emit machine-readable verdict.
- `scripts/agent-contract.sh` - CI entry point for the sidecar contract.
- `scripts/test_agent_sidecar.py` - deterministic sidecar unit tests.

## Invariants

- Promotion never weakens gates.
- Promotion never bypasses human boundary.
- Replay artifacts are disposable; verified playbooks are auditable.
- Self-improvement may change playbooks/docs/scripts, but not frozen Lore
  analysis contracts without human approval.
