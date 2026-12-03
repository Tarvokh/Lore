# LORE

[![CI (Ubuntu + Windows)](https://github.com/Tarvokh/Lore/actions/workflows/lore.yml/badge.svg)](https://github.com/Tarvokh/Lore/actions/workflows/lore.yml)
[![Latest Release](https://img.shields.io/github/v/release/Tarvokh/Lore)](https://github.com/Tarvokh/Lore/releases/latest)
![Languages: Rust & Go](https://img.shields.io/badge/languages-Rust%20%7C%20Go-informational)
![Contract: Proof or Silence](https://img.shields.io/badge/contract-edges__without__basis%20%3D%200-brightgreen)

**Sub-second, deterministic architectural & capability enforcement for Rust and Go — no full build required.**

Lore scans a workspace without compiling dependencies, constructs a deterministic architecture graph, enforces package, transitive path, and external capability boundaries (`[package_rules]`, `[path_rules]`, `[capability_rules]`), reveals external library communication pipes (`lore pipes`), and records *why* every call edge exists — or why it was refused. It is not a typechecker and not a replacement for `rust-analyzer` or `gopls`. Every emitted edge is syntax-proven or explicitly labeled; every refusal is explainable.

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
| **Impact** | Proof-carrying impact analysis: transitive proven callers + honest workspace uncertainty boundary. |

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
# Deterministic parallel scan into a snapshot
lore scan --root . . -j 4 --out snap.json

# One-shot architectural check (scan + [package_rules]/[path_rules] + evidence policy)
lore check . -j 4
lore check . -j 4 --sarif > lore-results.sarif   # SARIF 2.1.0 for GitHub Code Scanning / PR annotations

# Explain why an edge exists or is absent (supports unit name, file::name, hex prefix, or UnitId)
lore why --from run_scan --snapshot snap.json
lore why --from lore-cli/src/scan.rs::run_scan --to from_args --snapshot snap.json

# Proof-carrying PR impact analysis (proven callers + honest workspace uncertain boundary)
lore impact snap.json --target lore-cli/src/scan.rs --depth 3
lore impact snap.json --git-diff HEAD~1..HEAD --json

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

## Command Surface

| Command | Purpose |
|---|---|
| `scan` | Parse a tree into a snapshot JSON (`-j N` deterministic parallel parsing). |
| `check` | One-shot scan + rules + policy (`--sarif` for GitHub Code Scanning, optional structure/graph). |
| `diff` | Compare two snapshots. |
| `why` | Explain file/unit/call decisions, transitive paths (`--from A --to B`), external pipes (`--to std::fs`), or record manual ADRs (`--note`). |
| `impact` | Compute proven callers/callees with shortest `proof_chain` and honest workspace uncertain boundary (`--target`, `--git-diff`). |
| `pipes` | Reveal verified external library communication pipes (direct + transitive via Tarjan SCC + BitSet, with shortest proof chains). |
| `suggest` | List name-only proxy suggestions from evidence. |
| `policy` | Verify evidence/provenance contract and optional heuristic cap. |
| `rules` | Check `[package_rules]`, `[path_rules]` (direct + `forbid_transitive`), and `[capability_rules]` (`--sarif`, `--json`). |
| `structure` | Summarize packages/units. |
| `graph` | Emit package dependency graph (Mermaid). |
| `topology` | Render a self-contained deterministic topology HTML. |
| `history` | Track a UnitId across memory/snapshots. |
| `drift` | Replay architectural changes across memory. |

---

## Real-World Benchmarks

Measured with the `--release` binary (`-j 4`, no build step required, `0` failed/partial files, `0` `edges_without_basis`, `0` `heuristic_edges`):

| Repository | Language | Files | Units | Proven `Calls` | `Implements` | Ext. Libs (`pipes`) | Time (`-j 4`) |
|---|---|---:|---:|---:|---:|---:|---:|
| [`serde-rs/json`](https://github.com/serde-rs/json) | Rust | 37 | 939 | 425 | 12 | — | **171 ms** |
| [`go-chi/chi`](https://github.com/go-chi/chi) | Go | 90 | 576 | 833 | 1 | 37 | **257 ms** |
| [`BurntSushi/ripgrep`](https://github.com/BurntSushi/ripgrep) | Rust | 88 | 3,797 | 4,131 | — | 42 | **367 ms** |
| `Tarvokh/Lore` (self-scan) | Rust | 44 | 1,046 | 1,393 | 2 | 16 | **465 ms** |
| [`tokio-rs/tokio`](https://github.com/tokio-rs/tokio) | Rust | 461 | 6,950 | 2,837 | 76 | 53 | **649 ms** |
| [`prometheus/prometheus`](https://github.com/prometheus/prometheus) | Go | 770 | 12,846 | 18,070 | 68 | 237 | **3.61 s** |

---

## GitHub Code Scanning (SARIF 2.1.0)

Drop this job into `.github/workflows/lore.yml` to surface `[package_rules]`, `[path_rules]`, and evidence policy violations directly on Pull Requests:

```yaml
permissions:
  contents: read
  security-events: write

jobs:
  lore-check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Run Lore architectural check (SARIF)
        run: lore check . -j 4 --sarif > lore-results.sarif
      - name: Upload SARIF to GitHub Code Scanning
        if: always()
        uses: github/codeql-action/upload-sarif@v3
        with:
          sarif_file: lore-results.sarif
```

---

## Architecture

```text
Lore/
├── lore-ir/          Frozen IR: SemanticUnit, Edge, hashes, snapshots, reasons
├── lore-parser/      Pure language frontends (Rust tree-sitter, Go proof-only)
├── lore-git/         Deterministic git reason harvesting
├── lore-cli/         Parallel scan, call graph, rules, policy, why, impact, CLI
├── docs/             Executable JSON contract, operator guide, frontend specs
├── scripts/          Single-source CI contract (lore-ci.sh) and architecture gate
├── .github/          Ubuntu + Windows CI matrix (fmt, clippy, full contract)
└── lore.toml         Declarative [package_rules], [path_rules], and [call_graph]
```

Key boundaries:

- **Parser is pure**: source in, facts out. No git, no memory, no model calls.
- **IR is frozen**: `SemanticUnit` and `Edge` keep their contract; evidence stays outside `graph_hash`.
- **CLI orchestrates**: filesystem, Cargo/Go module facts, project-wide resolution, rules, policy, impact.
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
