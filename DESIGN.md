# LORE Core Design (v0.1.x)

## 1. Mission
LORE is not a linter or an AI code generator. It is an architectural memory engine. It extracts a deterministic semantic graph (units, containment edges, and "why" reasons from doc comments) to preserve architectural intent.

## 2. Frozen identity contract
- Paths relative to `--root` or auto-discovered `.git` root.
- `canonicalize_relative` = pure `std::path::Component` stack; no std::fs identity, no aliases.
- UnitId from stable parts (kind + normalized path + name [+ scope]); no line numbers.

## 3. Pipeline
- lore-cli: discover files, enforce root, format output (text/JSON)
- lore-parser: Parser trait (Rust backend stable; other languages not in this change)
- lore-ir: SemanticUnit, Reason, Edge, ArchitectureGraph

## 4. Scope v0.1.x
- IN: Rust scan, structural hotness, doc reasons, local in-memory
- OUT: Git churn, disk snapshots, parallel scan, agents, cross-language call graphs

## 5. Errors
- Identity/path/root errors → exit 1
- Per-file read/parse → warn + continue; files_failed / files_partial

## Discovery Policy
Default scan reads only lib and bin sources per cargo metadata. Files under tests/, target/, .git/, and non-lib/bin targets are skipped. --all-rs overrides and reads every .rs except target/ and .git/. skipped_files[] lists what file_allowed excluded. Invariant: files + files_skipped == candidates_considered.
