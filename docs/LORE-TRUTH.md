# LORE-TRUTH.md

## Crate dependency graph

```
lore-cli → lore-parser, lore-ir
lore-parser → lore-ir
lore-ir → (no workspace deps)
```

- `lore-ir` is the leaf: deterministic types, graph, memory, reasons. No workspace dependencies.
- `lore-parser` depends only on `lore-ir`: extracts declarations and Contains edges.
- `lore-cli` depends on both: orchestrates scan/diff/history/structure/rules/graph.

This layering is enforced by `lore rules`: `lore-ir` must not depend on `lore-cli` or `lore-parser`; `lore-parser` must not depend on `lore-cli`.

## What scan writes into JSON

Units: id, kind, name, file_path, content_hash (per declaration).
Counts: files, files_failed, files_partial, files_skipped, candidates_considered, unit_count, edges, reasons, unsafe_items, contains_edges, implements_edges, other_edges.
Stamps: lore_version, lore_parser_version, all_rs, cargo_metadata_available.
Skipped: skipped_files (sorted relative paths).
Packages: packages (sorted), package_dependency_edges (sorted from→to), package_dependency_edge_count.
Hotspots: rank, name, kind, file_path, hotness, why.
Partial files list. Units sorted by id.

## What diff compares

- Units: by id + content_hash (added/removed/changed/unchanged). Grouped by file_path in text.
- Package edges: added/removed/unchanged when both snapshots have package data; otherwise "no data in one or both snapshots".
- Stamp fields: warns on mismatch or pre-stamp, but still compares units (exit 0).

## What rules checks

Three hardcoded rules on package dependency edges only:
1. `no_package_cycles` — DFS cycle detection on package graph.
2. `ir_does_not_depend_upward` — no edge from lore-ir to lore-cli or lore-parser.
3. `parser_does_not_depend_on_cli` — no edge lore-parser → lore-cli.

Exit codes: 0 = all pass, 1 = rule failure, 2 = no package data.

## What graph emits

Mermaid flowchart of package dependency edges. Nodes sorted, edges sorted by (from, to). Isolated packages included. Sanitized node IDs for Mermaid compatibility.

## Depth ceiling

LORE sees declaration-level units only: file, module, function, struct, enum, trait, impl, method. Contains edges between them. Rare same-file Implements edges from a local type registry. Doc comments (///, //!) become Reasons. It does NOT see calls, use-imports, cross-file traits, macros, cfg, or types. It does NOT parse non-Rust languages. Package edges come from cargo metadata, not source analysis.
