# LORE Core Design (v0.1.x)

## 1. Mission
LORE is not a linter or an AI code generator. It is an architectural memory engine. It extracts a deterministic semantic graph (units, containment / `Implements` / `Calls` edges, and "why" reasons from doc comments and git) to preserve architectural intent. Every call decision — including one that deliberately produced no edge — has explainable evidence in a side table outside the frozen IR.

## 2. Frozen identity contract
- Paths relative to `--root` or auto-discovered `.git` root.
- `canonicalize_relative` = pure `std::path::Component` stack; no std::fs identity, no aliases.
- UnitId from stable parts (kind + normalized path + name [+ scope]); no line numbers.

## 3. Pipeline
- lore-cli: discover files, enforce root, run deterministic parallel parsing (`--jobs`),
  orchestrate Cargo/Go workspace discovery (`cargo_workspace`, `go_workspace`),
  resolve call graphs, enforce `[package_rules]` and `[path_rules]`, compute `impact`,
  format output (text/JSON), persist memory, and answer `why` / `drift`
- lore-parser: object-safe Parser trait (Rust tree-sitter + Go proof-only backends);
  emits units, scopes, `use`/import declarations, and syntactic call sites
- lore-git: git history → deterministic `Reason::from_commit` values
- lore-ir: eight-field SemanticUnit, Reason, 4-field Edge (`id, from, to, kind`),
  ArchitectureGraph, deterministic snapshots
- call resolution: `lore-cli/src/call_graph/{identity,keys,index,resolve,types,evidence}`

## 4. Scope v0.1.x
- IN: Rust and Go scans, deterministic parallel parsing (`--jobs`), structural hotness,
  doc and git reasons, disk-backed content snapshots, `lore drift`, crate/module-aware
  call graph with `use`/re-export/smart-pointer handling, `[package_rules]` + `[path_rules]`,
  `lore impact`, and per-decision evidence (`lore why`)
- OUT: full type inference for dynamic/untyped calls, agents, cross-language
  call graphs, `cfg`/macro semantics

All stored timestamps are content-derived logical values; no wall-clock or
randomness enters units, hashes, package edges, or evidence. See `docs/JSON.md`
for the executable contract.

## 5. Errors
- Identity/path/root errors → exit 1
- Per-file read/parse → warn + continue; files_failed / files_partial

## Discovery Policy
Default scan reads only lib and bin sources per cargo metadata. Files under tests/, target/, .git/, and non-lib/bin targets are skipped. --all-rs overrides and reads every .rs except target/ and .git/. skipped_files[] lists what file_allowed excluded. Invariant: files + files_skipped == candidates_considered.
