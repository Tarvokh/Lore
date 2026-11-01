# Changelog

## [0.1.23] — 2026-11-01
### Added
- `rules --json` includes `config_warnings` and supports `--strict-config` for unknown forbid packages
- Scan JSON now emits `constitution_digest` + `constitution_version` (Constitution of the scanned root)
- `lore diff` reports `constitution_changed` between snapshots

### Fixed
- Production `unwrap()` calls in lore-cli command layer replaced with graceful error handling (no runtime-path unwraps remain)
- Removed tautological runtime `assert!` invariants in scan (panic risk eliminated)

## [0.1.22] — 2026-10-18
### Fixed
- `lore scan --root . .` no longer skips all files (relative root identity fix)

### Added
- `scripts/lore-archive.sh` for dated snapshots
- `docs/AGENT.md` AI agent contract

## [0.1.21] — 2026-10-18
### Added
- README.md with Install section (cargo install --path lore-cli --force)
- scripts/install-lore.sh hardened (resolves repo root relative to script)
### Changed
- Banner and help mention full install command with --path lore-cli

## [0.1.20] — 2026-10-18
### Added
- `scripts/install-lore.sh` for installing `lore` on PATH
- Install section in docs/OPERATOR.md

### Changed
- Banner and help mention install path if `lore` is not on PATH

## [0.1.19] — 2026-10-18
### Changed
- Clearer CLI help text for programmers (about, long_about, examples)

## [0.1.18] — 2026-10-18
### Added
- `lore` (no subcommand) prints identity banner with emblem ASCII art
- `lore scan` quiet by default (single summary line); `--verbose`/`-v` for full report

## [0.1.17] — 2026-10-18
### Added
- `rules --json` includes `config` field (path or null)
- Config discovery from scan JSON `root` field
- `scripts/lore-gate.sh` supports optional third arg for `--config`
- Fixture test: forbid existing edge → exit 1

## [0.1.16] — 2026-10-18
### Fixed
- Config parse errors now reported as `invalid config` instead of `invalid JSON`

## [0.1.15] — 2026-10-18
### Changed
- lore.toml parsing uses official toml crate (replaced hand-rolled parser)
- rules prints config source path (config: ... or embedded defaults)
- invalid lore.toml via --config returns clear error (no silent fallback)

## [0.1.14] — 2026-10-18
### Changed
- `lore check` default output is quieter (preamble + rules); full scan/structure/graph behind `--verbose`
### Fixed
- `lore check` JSON mode no longer dumps scan text to stdout

## [0.1.13] — 2026-10-18
### Added
- `lore check <PATH>` one-shot gate: discover root, scan, rules, structure, graph
- `--json`, `--out`, `--no-structure`, `--no-graph`, `--all-rs` flags for check
- Clearer clap help with examples and depth ceiling

## [0.1.12] — 2026-10-18
### Fixed
- Mermaid display labels sanitized (newlines/tabs replaced with space)
- cargo metadata manifest path no longer panics on non-UTF-8 paths

## [0.1.11] — 2026-10-18
### Changed
- Split lore-cli/src/main.rs into modules (error, json_units, scan, diff, history, structure, rules, graph). Logic-preserving.

## [0.1.10] — 2026-10-18
### Added
- `lore graph <SCAN.json>` Mermaid package dependency export

## [0.1.9] — 2026-10-18
### Added
- `lore structure <SCAN.json>` deterministic structure summary
- `lore rules <SCAN.json>` package layer gates (no cycles, ir upward, parser to cli)

## [0.1.8] — 2026-10-18
### Added
- Package/crate dependency edges from cargo metadata: packages[], package_dependency_edges[], package_dependency_edge_count
- Text summary: packages: N, package_dependency_edges: M
- Package edge diff in `lore diff`: added/removed/unchanged when both snapshots have data

## [0.1.7] — 2026-09-27
### Added
- `lore history <UNIT_ID> --dir <DIR>` reads unit history across scan JSON snapshots
- `--json` output for `lore history`
- No SQLite
### Changed
- diff text groups units by file_path (display only; stamp unchanged)

## [0.1.6] — 2026-09-23
### Added
- Scan JSON/text stamp: lore_version, lore_parser_version, all_rs, cargo_metadata_available
- JSON skipped_files[] (sorted identity paths); files_skipped == skipped_files.len()
### Changed
- diff warns on stamp mismatch or pre-stamp snapshots; still compares units (exit 0)
### Fixed
- Dead CliError::NotRustFile removed

## [0.1.5] — 2026-09-15
### Added
- Default scan skips tests/ and, when cargo metadata works, keeps lib/bin sources only.
- `--all-rs`: all .rs except target/ and .git/.
- `files_skipped` in text and JSON; `files + files_skipped == candidates`.
- `cargo metadata` via subprocess; warn and fall back on failure.

## [0.1.2] — 2026-09-15
### Added
- CLI: JSON `partial_files` and text `warn: partial parse:` list partial identity paths
- CLI: `unsafe_items` count (unsafe fn, unsafe impl, unsafe blocks)
- CLI: `contains_edges`, `implements_edges`, `other_edges` edge-kind counts
- Parser: local type registry for `Implements` edges (`impl Trait for Type` only, same-file)
- Parser: `unsafe_count` in `ParseResult`
### Changed
- `ParseResult` now includes `unsafe_count: u32`

## [0.1.1] — 2026-09-15
### Added
- CLI: --json, --max-hotspots N
### Changed
- CLI empty-result messaging (no .rs / no units / hide empty hotspots)
- JSON hotspot hotness rounded to 2 decimal places
- CLI hotspots omit test modules and files under tests/ paths

## [0.1.0-identity] — 2026-09-15

### Fixed

- Unit identity is stable under a shared `--root` via pure `std::path::Component` stack (`canonicalize_relative`).
- Removed path-string aliases / special-case matches from production identity code.

### Added

- `lore scan <PATH> [--root <ROOT>]` with `.git` root discovery and `root:` / `files_partial` in summary.
- Partial-parse determinism test (earlier units keep IDs when a later syntax error exists).

### Notes

- Structural hotspots only; no Git churn.
- Rust-only parser (tree-sitter).
