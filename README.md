# LORE

**Structural memory for Rust and Go codebases.**

Lore scans a workspace, builds a deterministic architecture graph, and records *why* each call edge exists — or why it does not. It is not a typechecker, not a heuristic guesser, and not a second source of truth. Every emitted edge is syntax-proven or explicitly labeled; every refusal is explainable.

> Proof or silence.

---

## Why Lore

Most code intelligence tools trade certainty for coverage. Lore makes the opposite trade:

- **No invented edges.** An edge is emitted only when resolution is deterministic and defensible.
- **No silent guesses.** Heuristic or proxy decisions are labeled in `call_evidence`, never smuggled in as facts.
- **No opaque refusals.** Missing edges carry `refusal_code`, `missing_fact`, and a human/AI-readable `explain`.
- **Deterministic by contract.** Same input, same graph, same hashes. No wall-clock, no randomness in identity.

---

## What Lore Sees

| Layer | What it records |
|---|---|
| **Units** | Functions, methods, structs, enums, traits, impls, modules, files — with stable IDs and content hashes. |
| **Graph** | `Contains`, `Implements`, `Calls`, and package dependency edges. |
| **Call evidence** | Per-call decision table: `edge / no_candidates / ambiguous / recursive`, resolution strategy, lookups, receiver facts, refusal reason. |
| **Memory** | Append-only snapshots for history and drift. Identical trees converge; package-only changes are still visible. |
| **GUI** | Local-first investigation view over snapshots and live scan deltas. The GUI consumes Lore; it never computes edges. |

Supported frontends: **Rust** (tree-sitter) and **Go** (proof-only, conservative build constraints).

---

## Install

```bash
cargo install --path lore-cli --force
export PATH="$HOME/.cargo/bin:$PATH"   # Windows: ensure ~/.cargo/bin is on PATH
lore --help
```

> Do **not** run `cargo install --force` from the workspace root — the root is a virtual manifest. Always install `--path lore-cli`.

---

## Quick Start

```bash
# Scan a workspace into a snapshot
lore scan --root . . --out snap.json

# Check package rules and evidence policy
lore rules snap.json
lore policy snap.json

# Explain why an edge exists or is absent
lore why --from <CALLER_ID> --snapshot snap.json
lore suggest snap.json

# Compare snapshots / render views
lore diff old.json snap.json
lore graph snap.json
lore topology snap.json --out view.html
```

---

## Evidence Loop

Lore treats call resolution as an auditable decision, not a black box.

```bash
# Every decision for a caller, including absent edges
lore why --from <CALLER_ID> --snapshot snap.json

# Narrow to a specific edge
lore why --from <CALLER_ID> --to <CALLEE_ID> --snapshot snap.json

# Policy/contract check
lore policy snap.json

# Name-only proxy leads (never added to graph)
lore suggest snap.json
```

Each call record can answer:

- *Was an edge emitted?* — `decision`, `edge_added`
- *How was it resolved?* — `exact / inferred / heuristic / refused`
- *What type fact was used?* — `receiver_type`, `receiver_source`, `fact_link`
- *Why was it refused?* — `refusal_code`, `missing_fact`, `explain`
- *What was tried?* — `lookups[]` with tier, keys, candidate count

---

## Memory & Drift

```bash
# Record scans into local memory
lore scan --root . . --memory .lore-memory

# Track a unit over time
lore history <UNIT_ID> --memory .lore-memory

# Explain with persisted git reasons
lore why --unit <UNIT_ID> --memory .lore-memory --record

# Replay architectural drift
lore drift --memory .lore-memory
```

Memory is append-only and deterministic: identical full state converges, and package-only changes are reported even when `graph_hash` is unchanged.

---

## Local GUI

```bash
lore gui <folder> --port 8765
lore gui-status
lore gui-stop
```

The GUI is a local, loopback investigation surface. It renders snapshots, evidence, absent/refused decisions, and live scan deltas. It **never** mutates source, graph, or IR.

---

## Command Surface

| Command | Purpose |
|---|---|
| `scan` | Parse a tree into a snapshot JSON. |
| `check` | One-shot scan + rules (+ optional structure/graph). |
| `diff` | Compare two snapshots. |
| `why` | Explain file/unit/call decisions from memory or snapshot evidence. |
| `suggest` | List name-only proxy suggestions from evidence. |
| `policy` | Verify evidence/provenance contract and optional heuristic cap. |
| `rules` | Check package layer rules from `lore.toml`. |
| `structure` | Summarize packages/units. |
| `graph` | Emit package dependency graph (Mermaid). |
| `topology` | Render a self-contained deterministic topology HTML. |
| `history` | Track a UnitId across memory/snapshots. |
| `drift` | Replay architectural changes across memory. |
| `gui` / `gui-status` / `gui-stop` | Local investigation GUI. |

---

## Architecture

```text
lore-ir       Frozen IR: SemanticUnit, Edge, hashes, snapshots, reasons
lore-parser   Language frontends (Rust tree-sitter, Go proof-only parser)
lore-git      Deterministic git reason harvesting
lore-cli      Scan/orchestration, call graph, evidence, memory, GUI, CLI
```

Key boundaries:

- **Parser is pure**: source in, facts out. No git, no memory, no model calls.
- **IR is frozen**: `SemanticUnit` and `Edge` keep their contract; evidence stays outside `graph_hash`.
- **CLI orchestrates**: filesystem, Cargo/Go module facts, project-wide resolution, policy, GUI.
- **Evidence is auditable**: every decision can be inspected with `lore why`.

---

## Contracts & Docs

- [`docs/JSON.md`](docs/JSON.md) — Scan JSON contract, evidence model, memory, drift.
- [`docs/OPERATOR.md`](docs/OPERATOR.md) — Operator routine and exit codes.
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — Identity and layer boundaries.
- [`DESIGN.md`](DESIGN.md) — Design notes and invariants.
- [`CHANGELOG.md`](CHANGELOG.md) — Release history.

---

## Development

```bash
# Format
cargo fmt --all

# Lint
cargo clippy --workspace --locked --offline

# Tests
cargo test --workspace --locked --offline

# Full contract gate
bash scripts/lore-ci.sh
```

The CI contract is defined by `scripts/lore-ci.sh` and enforced in `.github/workflows/lore.yml`.

---

## Proof Discipline

Lore is intentionally conservative. It prefers an explained absence over a plausible lie. If you want maximum coverage at any cost, Lore is not that tool. If you want structural memory you can audit, diff, gate, and trust — that is the point.
