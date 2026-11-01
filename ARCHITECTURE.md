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

## Explicitly out of scope (v0.1)

- Temporal memory / Git history
- Multi-language parsers (Rust-only via tree-sitter)
- Parallel scan
- Disk-backed snapshots
- Agents / eBPF / ML
