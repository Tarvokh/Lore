# LORE Scan JSON Contract

## Schema version

Every scan JSON includes `"schema_version": 1` (integer). Readers must accept snapshots without this field (treat as version 1) and must ignore unknown fields.

## Required for diff / history

- `units` (array of objects), each with:
  - `id` (string) — deterministic UnitId
  - `kind` (string) — unit kind
  - `name` (string) — unit name
  - `file_path` (string) — repository-relative path
  - `content_hash` (string) — content hash

## Required for rules / graph

- `packages` (array of package name strings)
- `package_dependency_edges` (array of `{ "from": "...", "to": "..." }`)

If either is missing, rules exits with code 2 ("no package data").

## Informational (must not break unit diff if missing or extra)

- `lore_version`, `lore_parser_version`, `all_rs`, `cargo_metadata_available`
- `schema_version`, `files`, `files_failed`, `files_partial`, `files_skipped`
- `skipped_files`, `candidates_considered`
- `unit_count`, `edges`, `reasons`, `hotspots`, `partial_files`
- `unsafe_items`, `contains_edges`, `implements_edges`, `other_edges`
- `path`, `root`

## Compatibility rules

- Readers MUST accept snapshots without `schema_version` (treat as version 1).
- Readers MUST ignore unknown fields.
- FORBIDDEN: renaming or removing existing unit field names.
- FORBIDDEN: putting wall-clock into units, content_hash, or package edges.
- Old snapshots (pre-0.1.8) remain valid for unit diffing.
