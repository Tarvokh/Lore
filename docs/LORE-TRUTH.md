# LORE-TRUTH.md

## Crate dependency graph

```
lore-cli → lore-parser, lore-ir, lore-git
lore-parser → lore-ir
lore-git → lore-ir
lore-ir → (no workspace deps)
```

- `lore-ir` is the leaf: deterministic types, graph, memory, reasons. No workspace dependencies.
- `lore-parser` depends only on `lore-ir`: extracts declarations, scopes, `use`
  declarations, syntactic call sites, and Contains edges. It never touches
  git, memory, or models.
- `lore-git` depends only on `lore-ir`: turns `git log` into deterministic
  `Reason::from_commit` values. Its single I/O is the git invocation.
- `lore-cli` depends on all three: orchestrates scan/diff/history/drift/structure/
  rules/graph/why and owns the file-backed memory store.

`lore rules` enforces the corresponding **package-edge** rules on a scan JSON:
`lore-ir` must not depend on `lore-cli` or `lore-parser`; `lore-parser` must not
depend on `lore-cli`. It reads `package_dependency_edges`, not source imports or
`Cargo.toml` manifests directly. Source-import layering is a design rule, not an
executed check. `docs/JSON.md` is the executable JSON contract; this file is a
summary of it.

## What scan writes into JSON

Units: id, kind, name, file_path, content_hash (per declaration; the full IR
`SemanticUnit` has eight frozen fields, scope/evidence live outside it).
Counts: files, files_failed, files_partial, files_skipped, candidates_considered,
unit_count, edges, reasons, unsafe_items, contains_edges, implements_edges,
calls_edges, other_edges.
Stamps: schema_version, lore_version, lore_parser_version, all_rs,
cargo_metadata_available, path, root.
Identity: graph_hash — deterministic digest of units and graph edges.
State identity: architecture_hash — graph_hash plus canonical package names
and package dependency edges; use it to see Cargo.toml-only changes.
Skipped: skipped_files (sorted relative paths).
Packages: packages (sorted), package_dependency_edges (sorted from→to), package_dependency_edge_count.
Hotspots: rank, name, kind, file_path, hotness, why.
Partial files list. Units sorted by id.
Explanations: call_evidence — deterministic side table (decision, candidates,
lookup tiers, crate provenance, receiver fact, `resolution:
exact|inferred|heuristic|refused`, `fact_link:
literal|derived_literal|unique_name|none`, `proxy_candidates`) outside `lore-ir`
and outside `graph_hash`. `resolution` is the strategy attempted, `decision` is
its outcome; `lore why` prints both as an `axes:` line. `unique_name` marks the
`-> Type` name-uniqueness proxy — a second same-named function withdraws the
fact and the edge. `proxy_candidates` are unique-method-owner leads for plain
untyped calls; `lore suggest` labels them `proxy_unique_method_owner` and never
turns them into facts. The gate rejects inserted edges with no declared basis
and runs `lore policy`; `heuristic_edges` is visible only unless
`[call_graph] max_heuristic_edges` is configured.

## What diff compares

- Units: by id + content_hash (added/removed/changed/unchanged). Grouped by file_path in text.
- Package edges: added/removed/unchanged when both snapshots have package data; otherwise "no data in one or both snapshots".
- Stamp fields: warns on mismatch or pre-stamp, but still compares units (exit 0).

## What rules checks

1. Package-level rules (`[package_rules]` in `lore.toml`):
   - `no_package_cycles` — DFS cycle detection on package graph.
   - `forbid` pairs (defaulting to `ir_does_not_depend_upward` and `parser_does_not_depend_on_cli`).
2. Optional module/path-level boundary rules (`[path_rules]` in `lore.toml`):
   - `path_forbid` — enforces forbidden proven `Calls` edges between normalized `file_path` prefixes (e.g. `[["src/domain", "src/infra"]]`), enabling intra-crate governance on both Linux and Windows.

Exit codes: 0 = all pass, 1 = rule failure, 2 = no package data.

## What graph emits

Mermaid flowchart of package dependency edges. Nodes sorted, edges sorted by (from, to). Isolated packages included. Sanitized node IDs for Mermaid compatibility.

## What memory / why / drift do

- `lore scan --memory <DIR>` appends a compact `Snapshot` to `memory.json`.
  Timestamps and snapshot IDs are content-derived — the IR's own
  `from_graph` / `record` no longer call `Utc::now()`. `record` is idempotent
  for the same graph, and the CLI dedupes against the whole log by full state,
  so returning to an older state adds nothing; a change to packages or package
  edges also creates a new snapshot.
- `lore why --from <CALLER> --snapshot <FILE> [--to <CALLEE>] [--json]`
  reads **only** `call_evidence`. `<CALLER>` and `<CALLEE>` accept a full
  64-char `UnitId`, a unique short hex prefix (`>= 6` hex chars), `file::name`,
  or a unique bare unit name (ambiguous selectors fail loudly without guessing).
  Without `--to` it explains every decision of the caller, including
  `no_candidates` / `ambiguous` records with no edge.
  `lore why --unit <ID> --memory <DIR>` serves git-derived or persisted reasons.
- `lore impact <FILE> --target <PATH_OR_UNIT> [--depth N] [--json]`
  computes transitive proven callers, direct callees, and the honest
  `uncertain_boundary` separated into `workspace_candidate` vs `external_only`.
- `lore suggest <FILE> [--json]` reformats `proxy_candidates` only; it never
  rescans or changes the graph. `lore policy <FILE> [--config <TOML>] [--json]`
  checks the evidence contract and the optional heuristic cap; the gate calls it.
- `lore drift --memory <DIR>` reports changes between consecutive snapshots,
  including package-only changes.

## Depth ceiling

LORE sees declaration-level units only: file, module, function, struct, enum,
trait, impl, method. Containment and `Implements` edges come from the parser;
`Calls` edges are resolved project-wide from syntactic call sites. `use`
imports (including groups, aliases, globs, and public re-export chains) are
structural parser output. Call resolution uses scope suffixes, crate-aware
keys, and priority tiers, plus shallow receiver types from written syntax
facts (annotations, parameters, `impl` receivers, struct fields, written
constructors, unique written return types, written `clone` aliases, and
`Some(x)` over a written `Option<T>` in `match` / `if let` / `while let`) — but
**no full type inference**.
`obj.method()` is anchored by a recovered receiver type
(`resolution: "inferred"`) when one exists; with no
type fact a plain receiver is a labeled unique-bare-name match
(`resolution: "heuristic"`), while a chained/computed receiver is refused
outright (`resolution: "refused"`, no edge) instead of guessing a same-named
local helper. Plain receivers calling ubiquitous std-collection names
(`is_empty`, `len`, `get`, `find`) are refused for the same reason: a unique
local method with that name is not evidence about the receiver's type.
Ambiguous, external, or type-mismatched calls produce no edge.
Macros, `cfg`, full
Rust types, and non-Rust languages are out of scope. Package edges come from
`cargo metadata`, not source analysis. The trade-offs (first non-empty tier
wins, path fallback when metadata is unavailable, re-export chains bounded
only by a visited set) are described in `docs/JSON.md`; do not invent deeper
guarantees.
