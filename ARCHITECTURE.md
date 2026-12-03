# LORE Core — Architecture (v0.1)

## Identity (frozen)

1. CLI builds a lexical candidate under `--root` (or root found by walking up to `.git`). No `std::fs::canonicalize` is used for identity.
2. Final identity = `lore_ir::canonicalize_relative(candidate)`.
3. `canonicalize_relative` uses `std::path::Component` only:
   - `Normal` → push
   - `CurDir` → skip
   - `ParentDir` → pop or error if stack empty (escape)
   - `RootDir` / `Prefix` → error (must stay strictly relative)
   - empty result → error
4. No `std::fs`, no symlink resolution, no path-string aliases or repo-specific literals in production identity code. The algorithm is 100% generic.
5. Physical file open uses the OS path; only the string passed to `RustParser::parse` is the identity path (`file_path` in `UnitId`).
6. Leaving the repo is guarded by lexical root checks in `lore-cli` (candidate must be under `--root` as typed), not by `canonicalize_relative`.

Operational rule:

```bash
lore scan --root <repo> <path>
```

Directory and file scans under the same root must agree on `UnitId` / `file_path` for the same file (example: `lore-ir/src/types.rs`).

`ParseResult.partial` reflects `tree-sitter` `has_error()`; earlier complete items keep stable IDs when possible.

## Implemented layers

LORE is a four-crate workspace (`Cargo.toml`):

- `lore-ir` — frozen `SemanticUnit` (eight fields), `Edge` (`id, from, to,
  kind`), graph/hash logic, reasons, and in-memory snapshots. No workspace deps.
- `lore-parser` — object-safe `Parser` trait plus the Rust tree-sitter and Go
  proof-only backends. Depends only on `lore-ir`; exports units, scopes, `use`/
  import declarations, unresolved call sites, and partial-parse state. No git,
  memory, or models.
- `lore-git` — deterministic `Reason::from_commit` values from `git log`.
  Depends only on `lore-ir`; git invocation is its only I/O.
- `lore-cli` — filesystem walking, deterministic parallel parsing (`--jobs`),
  workspace discovery (`cargo_workspace`, `go_workspace`), orchestration, and
  all user-facing commands (`scan`, `diff`, `history`, `drift`, `structure`,
  `rules`, `policy`, `impact`, `graph`, `topology`, `why`, `suggest`).
  Depends on the other three and owns the file-backed memory store.

Call resolution lives in `lore-cli/src/call_graph/` (`identity`, `keys`,
`index`, `resolve`, `types`, `evidence`, golden tests). Cargo and Go workspace
discovery live in `lore-cli/src/cargo_workspace.rs` and
`lore-cli/src/go_workspace.rs`; `scan.rs` orchestrates parsing, resolution, and
JSON/memory emission. The frozen evidence corpus is an integration test under
`lore-cli/tests/`. Evidence and shallow receiver-type facts are side tables
outside the frozen IR and outside `graph_hash`.

## Explicitly out of scope

- Full Rust type inference (an explicit syntactic receiver fact is used as
  `Type::method` and labeled `inferred`; without one, `obj.method()` is a
  labeled `heuristic`)
- Cross-language call graphs
- Agents / eBPF / ML

Temporal memory, git history, and disk-backed snapshots are **in** scope: see
`lore-git`, `lore scan --memory <DIR>`, `lore history`, and `lore drift`.
Determinism rules for those paths are in `docs/JSON.md`.
